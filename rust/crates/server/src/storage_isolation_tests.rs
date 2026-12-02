use super::*;
use std::io::Read;
use std::net::TcpListener;

#[test]
fn auth_framing_is_binary_safe_and_reply_is_strict_and_redacted() {
    assert_eq!(
        resp_command(&["AUTH", "a\r\nb"]),
        b"*2\r\n$4\r\nAUTH\r\n$4\r\na\r\nb\r\n"
    );
    assert!(read_auth_reply(&mut &b"+OK\r\n"[..]).is_ok());
    for reply in [
        "-WRONGPASS sensitive\r\n",
        "+PONG\r\n",
        "+OK\n",
        "+OK",
        "",
        "$2\r\nOK\r\n",
    ] {
        assert_eq!(
            read_auth_reply(&mut reply.as_bytes()).unwrap_err(),
            "redis AUTH rejected"
        );
    }
}

#[test]
fn auth_round_trip_leaves_subsequent_reply_intact() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let peer = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let expected = resp_command(&["AUTH", "test-password"]);
        let mut actual = vec![0; expected.len()];
        stream.read_exact(&mut actual).unwrap();
        assert_eq!(actual, expected);
        stream.write_all(b"+OK\r\n").unwrap();
        let expected = resp_command(&["GET", "key"]);
        let mut actual = vec![0; expected.len()];
        stream.read_exact(&mut actual).unwrap();
        assert_eq!(actual, expected);
        stream.write_all(b"$5\r\nvalue\r\n").unwrap();
    });
    let mut stream = TcpStream::connect(addr).unwrap();
    redis_auth(&mut stream, "test-password").unwrap();
    stream.write_all(&resp_command(&["GET", "key"])).unwrap();
    assert_eq!(
        read_bulk_reply(&mut BufReader::new(stream)).unwrap(),
        Some("value".into())
    );
    peer.join().unwrap();
}
