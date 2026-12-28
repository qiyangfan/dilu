use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::{self, JoinHandle};

pub fn serve_once(
    status: &'static str,
    body: impl Into<String>,
) -> io::Result<(String, JoinHandle<io::Result<String>>)> {
    let body = body.into();
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let worker = thread::spawn(move || {
        let (stream, _) = listener.accept()?;
        let mut reader = BufReader::new(stream);
        let request = read_request(&mut reader)?;
        write_response(&mut reader, status, &body)?;
        Ok(request)
    });

    Ok((format!("http://{address}/"), worker))
}

fn read_request(reader: &mut BufReader<TcpStream>) -> io::Result<String> {
    let mut request = String::new();
    let mut line = String::new();
    reader.read_line(&mut line)?;
    request.push_str(&line);
    let mut content_length = 0;
    loop {
        line.clear();
        reader.read_line(&mut line)?;
        request.push_str(&line);
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut request_body = vec![0; content_length];
    reader.read_exact(&mut request_body)?;
    request.push_str(&String::from_utf8_lossy(&request_body));
    Ok(request)
}

fn write_response(reader: &mut BufReader<TcpStream>, status: &str, body: &str) -> io::Result<()> {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    reader.get_mut().write_all(response.as_bytes())
}
