//! AWS Signature Version 4 签名（Bedrock Converse 专用）。
//!
//! 只实现签名所需最小集合：HMAC-SHA256 在本地用 sha2 拼装，不引入额外依赖。
//! 三处复用（过程事件/最终请求/错误路径都经过同一入口），避免各 provider
//! 各写一套导致签名口径漂移。

use sha2::{Digest, Sha256};

use dilu_core::{ProviderError, ProviderErrorKind};

#[derive(Clone, Debug)]
pub struct SigV4Credentials {
    pub access_key: String,
    pub secret_key: String,
    pub session_token: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SignedHeaders {
    pub headers: Vec<(String, String)>,
    #[allow(dead_code)]
    pub canonical_request_hash: String,
    #[allow(dead_code)]
    pub signature: String,
}

/// 签名输入；`timestamp` 为 `YYYYMMDDTHHMMSSZ`（UTC），便于测试注入固定时间。
pub struct SigV4Request<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub existing_headers: &'a [(String, String)],
    pub payload: &'a [u8],
    pub region: &'a str,
    pub service: &'a str,
    pub credentials: &'a SigV4Credentials,
    pub timestamp: &'a str,
}

/// 生成签名请求头（含 host、x-amz-date、x-amz-security-token、authorization）。
pub fn sign_request(request: &SigV4Request<'_>) -> Result<SignedHeaders, ProviderError> {
    let SigV4Request {
        method,
        url,
        existing_headers,
        payload,
        region,
        service,
        credentials,
        timestamp,
    } = request;
    let parsed = parse_url(url)?;
    let date = timestamp
        .get(..8)
        .filter(|_| timestamp.len() == 16 && timestamp.as_bytes().get(8) == Some(&b'T'))
        .ok_or_else(invalid_sigv4)?;
    let payload_hash = hex(&Sha256::digest(payload));

    let mut headers: Vec<(String, String)> = existing_headers
        .iter()
        .filter(|(name, _)| !name.eq_ignore_ascii_case("host"))
        .map(|(name, value)| (name.to_ascii_lowercase(), canonical_header_value(value)))
        .collect();
    headers.push(("host".to_owned(), parsed.host_header.clone()));
    headers.push(("x-amz-date".to_owned(), (*timestamp).to_owned()));
    if let Some(token) = &credentials.session_token {
        headers.push(("x-amz-security-token".to_owned(), token.trim().to_owned()));
    }
    headers.sort_by(|a, b| a.0.cmp(&b.0));
    headers.dedup_by(|a, b| a.0 == b.0);

    let canonical_headers = headers
        .iter()
        .map(|(name, value)| format!("{name}:{}\n", value))
        .collect::<String>();
    let signed_headers = headers
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>()
        .join(";");

    let canonical_query = canonical_query(&parsed.query);
    let canonical_request = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        method.to_ascii_uppercase(),
        canonical_uri(&parsed.path),
        canonical_query,
        canonical_headers,
        signed_headers,
        payload_hash
    );
    let canonical_request_hash = hex(&Sha256::digest(canonical_request.as_bytes()));

    let scope = format!("{date}/{region}/{service}/aws4_request");
    let string_to_sign =
        format!("AWS4-HMAC-SHA256\n{timestamp}\n{scope}\n{canonical_request_hash}");
    let initial = format!("AWS4{}", credentials.secret_key);
    let date_key = hmac_sha256(initial.as_bytes(), date.as_bytes());
    let region_key = hmac_sha256(&date_key, region.as_bytes());
    let service_key = hmac_sha256(&region_key, service.as_bytes());
    let signing_key = hmac_sha256(&service_key, b"aws4_request");
    let signature = hex(&hmac_sha256(&signing_key, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
        credentials.access_key
    );
    headers.push(("authorization".to_owned(), authorization));

    Ok(SignedHeaders {
        headers,
        canonical_request_hash,
        signature,
    })
}

/// 当前 UTC 时间的 SigV4 时间戳（`YYYYMMDDTHHMMSSZ`）。
pub fn current_timestamp() -> Option<String> {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    timestamp_from_unix(seconds)
}

fn timestamp_from_unix(seconds: u64) -> Option<String> {
    let days = seconds / 86_400;
    let rem = seconds % 86_400;
    let (year, month, day) = civil_from_days(i64::try_from(days).ok()?);
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    Some(format!(
        "{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z"
    ))
}

/// Howard Hinnant 的 civil-from-days 逆变换，从 1970-01-01 起的天数还原公历日期。
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

struct ParsedUrl {
    host_header: String,
    path: String,
    query: String,
}

fn canonical_header_value(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse_url(url: &str) -> Result<ParsedUrl, ProviderError> {
    let (scheme, rest) = url.split_once("://").ok_or_else(invalid_sigv4)?;
    let default_port = match scheme.to_ascii_lowercase().as_str() {
        "https" => 443,
        "http" => 80,
        _ => return Err(invalid_sigv4()),
    };
    let (authority, path_query) = rest.split_once('/').map_or((rest, ""), |(a, p)| (a, p));
    if authority.is_empty() || authority.contains('@') {
        return Err(invalid_sigv4());
    }
    let path_query = format!("/{path_query}");
    let (path, query) = path_query
        .split_once('?')
        .map_or((path_query.as_str(), ""), |(p, q)| (p, q));
    let host_header = if let Some(rest) = authority.strip_prefix('[') {
        // IPv6 字面量：保留方括号，端口按冒号后的尾段剥离。
        let close = rest.find(']').ok_or_else(invalid_sigv4)?;
        let host = &authority[..close + 2];
        let suffix = &authority[close + 2..];
        match suffix {
            "" => host.to_owned(),
            port if port.starts_with(':') => {
                let port = port[1..].parse::<u16>().map_err(|_| invalid_sigv4())?;
                if port == default_port {
                    host.to_owned()
                } else {
                    format!("{host}:{port}")
                }
            }
            _ => return Err(invalid_sigv4()),
        }
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        if port.is_empty() || port.chars().all(|c| c.is_ascii_digit()) {
            let parsed = port.parse::<u16>().map_err(|_| invalid_sigv4())?;
            if parsed == default_port {
                host.to_owned()
            } else {
                format!("{host}:{parsed}")
            }
        } else {
            authority.to_owned()
        }
    } else {
        authority.to_owned()
    };
    if host_header.is_empty() {
        return Err(invalid_sigv4());
    }
    Ok(ParsedUrl {
        host_header,
        path: path.to_owned(),
        query: query.to_owned(),
    })
}

fn canonical_uri(path: &str) -> String {
    if path.is_empty() {
        return "/".to_owned();
    }
    percent_encode(path, false)
}

fn canonical_query(query: &str) -> String {
    if query.is_empty() {
        return String::new();
    }
    let mut pairs: Vec<(String, String)> = query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (
                percent_encode(&percent_decode_plus(key), true),
                percent_encode(&percent_decode_plus(value), true),
            )
        })
        .collect();
    pairs.sort();
    pairs
        .into_iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("&")
}

fn percent_encode(input: &str, encode_slash: bool) -> String {
    let mut output = String::new();
    for byte in input.bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if unreserved || (!encode_slash && byte == b'/') {
            output.push(char::from(byte));
        } else {
            output.push_str(&format!("%{byte:02X}"));
        }
    }
    output
}

fn percent_decode_plus(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                output.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(decoded) => {
                        output.push(decoded);
                        index += 3;
                    }
                    Err(_) => {
                        output.push(b'%');
                        index += 1;
                    }
                }
            }
            byte => {
                output.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut key_block = [0_u8; BLOCK];
    if key.len() > BLOCK {
        key_block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(key_block.map(|byte| byte ^ 0x36));
    inner.update(data);
    let inner_hash = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(key_block.map(|byte| byte ^ 0x5c));
    outer.update(inner_hash);
    outer.finalize().into()
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push_str(&format!("{byte:02x}"));
    }
    output
}

fn invalid_sigv4() -> ProviderError {
    ProviderError::new(ProviderErrorKind::InvalidEndpoint, None)
}

#[cfg(test)]
mod tests {
    #![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
    use super::*;

    /// AWS 官方 IAM ListUsers 文档样例（GET + 固定时间），核对规范请求哈希与最终签名。
    #[test]
    fn aws_documented_get_vector() {
        let credentials = SigV4Credentials {
            access_key: "AKIDEXAMPLE".to_owned(),
            secret_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".to_owned(),
            session_token: None,
        };
        let signed = sign_request(&SigV4Request {
            method: "GET",
            url: "https://iam.amazonaws.com/?Action=ListUsers&Version=2010-05-08",
            existing_headers: &[(
                "Content-Type".to_owned(),
                "application/x-www-form-urlencoded; charset=utf-8".to_owned(),
            )],
            payload: b"",
            region: "us-east-1",
            service: "iam",
            credentials: &credentials,
            timestamp: "20150830T123600Z",
        })
        .expect("vector signs");
        assert_eq!(
            signed.signature,
            "5d672d79c15b13162d9279b0855cfba6789a8edb4c82c400e06b5924a6f2b5d7"
        );
        let authorization = signed
            .headers
            .iter()
            .find(|(name, _)| name == "authorization")
            .map(|(_, value)| value.as_str())
            .unwrap_or_default();
        assert!(authorization.contains("SignedHeaders=content-type;host;x-amz-date"));
        assert!(
            authorization.contains("Credential=AKIDEXAMPLE/20150830/us-east-1/iam/aws4_request")
        );
    }

    #[test]
    fn canonical_header_value_collapses_whitespace() {
        assert_eq!(canonical_header_value("  a\t b   c  "), "a b c");
    }

    #[test]
    fn timestamp_epoch_and_leap_day() {
        assert_eq!(timestamp_from_unix(0).as_deref(), Some("19700101T000000Z"));
        assert_eq!(
            timestamp_from_unix(1_709_251_199).as_deref(),
            Some("20240229T235959Z")
        );
    }

    #[test]
    fn canonical_query_sorts_and_encodes() {
        assert_eq!(
            canonical_query("b=2&a=hello+world&a=%2F"),
            "a=%2F&a=hello%20world&b=2"
        );
    }
}
