use std::io::Read;
use std::net::IpAddr;
use std::time::Duration;

use dilu_core::{ProviderError, ProviderErrorKind};
use serde_json::Value;

const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

pub(crate) fn validate_loopback_endpoint(endpoint: &str) -> Result<(), ProviderError> {
    let invalid_endpoint = || ProviderError::new(ProviderErrorKind::InvalidEndpoint, None);
    let Some((scheme, remainder)) = endpoint.split_once("://") else {
        return Err(invalid_endpoint());
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(invalid_endpoint());
    }

    let authority = remainder.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err(invalid_endpoint());
    }
    let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let Some((host, suffix)) = bracketed.split_once(']') else {
            return Err(invalid_endpoint());
        };
        let port = if suffix.is_empty() {
            None
        } else {
            Some(suffix.strip_prefix(':').ok_or_else(invalid_endpoint)?)
        };
        (host, port)
    } else {
        let mut parts = authority.split(':');
        let host = parts.next().unwrap_or_default();
        let port = parts.next();
        if parts.next().is_some() {
            return Err(invalid_endpoint());
        }
        (host, port)
    };
    if port.is_some_and(|port| port.parse::<u16>().is_err()) {
        return Err(invalid_endpoint());
    }

    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback());
    if loopback {
        Ok(())
    } else {
        Err(invalid_endpoint())
    }
}

pub(crate) struct ProviderHttpClient {
    agent: ureq::Agent,
}

impl ProviderHttpClient {
    pub(crate) fn new() -> Result<Self, ProviderError> {
        Self::with_timeout(Duration::from_secs(60))
    }

    fn with_timeout(timeout: Duration) -> Result<Self, ProviderError> {
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::NativeTls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build();
        let agent = ureq::config::Config::builder()
            // 整次请求预算（ADR-0010/0012：有限整次超时）：分相位超时各自
            // 计时挡不住慢滴流（每次读都在窗口内、总量无界），全局预算兜底。
            .timeout_global(Some(timeout))
            .timeout_connect(Some(timeout))
            .timeout_per_read(Some(timeout))
            .timeout_send_body(Some(timeout))
            .max_redirects(0)
            .tls_config(tls)
            .build()
            .new_agent();

        Ok(Self { agent })
    }

    pub(crate) fn post_json(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: &Value,
    ) -> Result<Value, ProviderError> {
        let mut request = self.agent.post(url);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }

        let response = match request.send_json(body) {
            Ok(response) => response,
            Err(ureq::Error::StatusCode(status)) => {
                return Err(ProviderError::new(
                    ProviderErrorKind::HttpStatus,
                    Some(status),
                ));
            }
            // 超时细分（P2）：整体预算与分相位超时单独成类，供上层按类分流。
            Err(ureq::Error::Timeout(_)) => {
                return Err(ProviderError::new(ProviderErrorKind::Timeout, None));
            }
            Err(_) => return Err(ProviderError::new(ProviderErrorKind::Transport, None)),
        };

        let status = response.status().as_u16();
        // 4xx/5xx 已走 StatusCode 分支（默认 http_status_as_error）；3xx 在
        // max_redirects(0) 下以响应形态返回，这里统一按 HttpStatus 归类
        // （评审曾判该复查为死分支，redirect 测试实证 3xx 需要它）。
        if !(200..300).contains(&status) {
            return Err(ProviderError::new(
                ProviderErrorKind::HttpStatus,
                Some(status),
            ));
        }

        let mut body = Vec::new();
        let mut reader = response
            .into_parts()
            .1
            .into_reader()
            .take((MAX_RESPONSE_BYTES + 1) as u64);
        if let Err(error) = reader.read_to_end(&mut body) {
            // 读体阶段的超时（整体预算/相位窗口）同样归 Timeout 类：tcp 读
            // 路径产 TimedOut/WouldBlock；预算兜底把 ureq::Error::Timeout 以
            // io::Error::other 装箱，downcast 还原后再判。
            let timed_out = matches!(
                error.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) || error
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<ureq::Error>())
                .is_some_and(|wrapped| matches!(wrapped, ureq::Error::Timeout(_)));
            let kind = if timed_out {
                ProviderErrorKind::Timeout
            } else {
                ProviderErrorKind::Transport
            };
            return Err(ProviderError::new(kind, Some(status)));
        }
        if body.len() > MAX_RESPONSE_BYTES {
            return Err(ProviderError::new(
                ProviderErrorKind::ResponseTooLarge,
                Some(status),
            ));
        }
        serde_json::from_slice(&body)
            .map_err(|_| ProviderError::new(ProviderErrorKind::InvalidResponse, Some(status)))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    use dilu_core::ProviderErrorKind;
    use serde_json::{Value, json};

    use super::{MAX_RESPONSE_BYTES, ProviderHttpClient};

    fn serve_once(status: &str, headers: &str, body: &str) -> (String, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let body = body.to_owned();
        let status = status.to_owned();
        let headers = headers.to_owned();
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            read_request(&mut stream);
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
        });

        (format!("http://{address}/"), worker)
    }

    fn read_request(stream: &mut TcpStream) {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let mut content_length = 0;

        loop {
            line.clear();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                content_length = value.trim().parse().unwrap();
            }
        }

        let mut body = vec![0; content_length];
        reader.read_exact(&mut body).unwrap();
    }

    fn client(timeout: Duration) -> ProviderHttpClient {
        ProviderHttpClient::with_timeout(timeout).unwrap()
    }

    #[test]
    fn post_json_returns_valid_response() {
        let (url, worker) = serve_once("200 OK", "", r#"{"ok":true}"#);

        let response = client(Duration::from_secs(1))
            .post_json(&url, &[], &json!({"input": "hello"}))
            .unwrap();

        assert_eq!(response, json!({"ok": true}));
        worker.join().unwrap();
    }

    #[test]
    fn http_error_does_not_include_response_or_credential() {
        let secret = "secret-value";
        let auth = format!("Bearer {secret}");
        let (url, worker) = serve_once("401 Unauthorized", "", secret);

        let error = client(Duration::from_secs(1))
            .post_json(
                &url,
                &[("Authorization", auth.as_str())],
                &json!({"input": "hello"}),
            )
            .unwrap_err();

        assert_eq!(error.kind, ProviderErrorKind::HttpStatus);
        assert_eq!(error.status, Some(401));
        assert!(!error.to_string().contains(secret));
        worker.join().unwrap();
    }

    #[test]
    fn invalid_json_has_a_typed_error() {
        let (url, worker) = serve_once("200 OK", "", "not-json");

        let error = client(Duration::from_secs(1))
            .post_json(&url, &[], &json!({"input": "hello"}))
            .unwrap_err();

        assert_eq!(error.kind, ProviderErrorKind::InvalidResponse);
        worker.join().unwrap();
    }

    #[test]
    fn redirect_is_returned_without_following_it() {
        let (url, worker) = serve_once("302 Found", "Location: http://127.0.0.1:9/\r\n", "");

        let error = client(Duration::from_secs(1))
            .post_json(&url, &[], &json!({"input": "hello"}))
            .unwrap_err();

        assert_eq!(error.kind, ProviderErrorKind::HttpStatus);
        assert_eq!(error.status, Some(302));
        worker.join().unwrap();
    }

    #[test]
    fn oversized_response_has_a_typed_error() {
        let body = "x".repeat(MAX_RESPONSE_BYTES + 1);
        let (url, worker) = serve_once("200 OK", "", &body);

        let error = client(Duration::from_secs(1))
            .post_json(&url, &[], &json!({"input": "hello"}))
            .unwrap_err();

        assert_eq!(error.kind, ProviderErrorKind::ResponseTooLarge);
        worker.join().unwrap();
    }

    /// 慢滴流命中全局预算（P1-4）：分相位超时各自计时，服务器每 30ms 滴
    /// 一段即可让整次请求无界延长（每次读窗口都在相位限额内）；总预算
    /// 50ms 必须把它断下来。
    #[test]
    fn slow_drip_response_hits_the_global_budget() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            read_request(&mut stream);
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 4\r\nConnection: close\r\n\r\n{",
            );
            thread::sleep(Duration::from_millis(30));
            let _ = stream.write_all(b"{\"");
            thread::sleep(Duration::from_millis(30));
            let _ = stream.write_all(b"ok\"}");
        });

        let error = client(Duration::from_millis(50))
            .post_json(&format!("http://{address}/"), &[], &Value::Null)
            .unwrap_err();

        // 超时细分（P2）：超时不再与 DNS/TLS 等传输失败混为 Transport，
        // 上层按错误类分流（如重试策略只重试超时类）。
        assert_eq!(error.kind, ProviderErrorKind::Timeout);
        worker.join().unwrap();
    }

    #[test]
    fn stalled_response_times_out() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            read_request(&mut stream);
            thread::sleep(Duration::from_millis(200));
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
        });

        let error = client(Duration::from_millis(50))
            .post_json(&format!("http://{address}/"), &[], &Value::Null)
            .unwrap_err();

        assert_eq!(error.kind, ProviderErrorKind::Timeout);
        worker.join().unwrap();
    }
}
