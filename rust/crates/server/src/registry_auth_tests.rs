use super::*;
use std::net::TcpListener;

#[test]
fn registry_auth_is_exact_authority_not_a_prefix_or_userinfo() {
    let auth = serde_json::json!({"auths":{"registry:5001":{"auth":"dXNlcjpwYXNz"}}});
    assert_eq!(
        registry_auth_header(&auth, "http://registry:5001/v2/"),
        Some("dXNlcjpwYXNz")
    );
    for url in [
        "http://registry:5000/v2/",
        "http://registry:5001.evil/v2/",
        "http://registry:5001@evil/v2/",
        "http://evil/registry:5001",
        "http://registry/v2/",
        "ftp://registry:5001/v2/",
    ] {
        assert_eq!(registry_auth_header(&auth, url), None, "{url}");
    }
    let auth = serde_json::json!({"auths":{"registry:5001":{"auth":"bad\r\nheader"}}});
    assert_eq!(
        registry_auth_header(&auth, "http://registry:5001/v2/"),
        None
    );
}

#[test]
fn registry_requests_send_auth_only_to_named_authority_and_do_not_follow_redirects() {
    for authorized in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let other = TcpListener::bind("127.0.0.1:0").unwrap();
        other.set_nonblocking(true).unwrap();
        let target = format!("http://{}/stolen", other.local_addr().unwrap());
        let peer = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = String::new();
            let mut reader = BufReader::new(&mut stream);
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                request.push_str(&line);
                if line == "\r\n" {
                    break;
                }
            }
            write!(stream, "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            request
        });
        let authority = if authorized {
            address.clone()
        } else {
            "other:5001".into()
        };
        let auth = serde_json::json!({"auths":{authority:{"auth":"dXNlcjpwYXNz"}}});
        let url = format!("http://{address}/v2/");
        let response = registry_request_with_auth(minreq::get(&url), &auth, &url)
            .send()
            .unwrap();
        assert_eq!(response.status_code, 302);
        let request = peer.join().unwrap().to_ascii_lowercase();
        assert_eq!(
            request.contains("authorization: basic dxnlcjpwyxnz"),
            authorized
        );
        assert_eq!(
            other.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}
