//! The bounded single-frame transport used to redeem a cluster invitation.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

pub(in crate::cluster) const MAX_JOIN_RESPONSE_BYTES: usize = 64 * 1024;

pub(in crate::cluster) fn exchange(
    address: SocketAddr,
    message: &[u8],
    timeout: Duration,
) -> io::Result<Vec<u8>> {
    let mut stream = TcpStream::connect_timeout(&address, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    write!(
        stream,
        "POST /cluster HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        address,
        message.len()
    )?;
    stream.write_all(message)?;
    read_join_response(&mut stream)
}

fn read_join_response(mut reader: impl Read) -> io::Result<Vec<u8>> {
    let mut response = Vec::new();
    reader
        .by_ref()
        .take((MAX_JOIN_RESPONSE_BYTES + 1) as u64)
        .read_to_end(&mut response)?;
    if response.len() > MAX_JOIN_RESPONSE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "join response exceeds its size limit",
        ));
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn join_response_read_is_bounded_to_64_kibibytes() {
        let response = vec![b'x'; MAX_JOIN_RESPONSE_BYTES];
        assert_eq!(
            read_join_response(Cursor::new(&response)).unwrap(),
            response
        );
        assert!(read_join_response(Cursor::new(vec![b'x'; MAX_JOIN_RESPONSE_BYTES + 1])).is_err());
    }
}
