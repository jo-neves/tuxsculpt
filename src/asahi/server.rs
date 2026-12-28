//! Offers files to a program on this computer. Asahi's installer only takes extra files from web
//! addresses, and reads them in parts.

use std::{
    hash::{BuildHasher as _, RandomState},
    io::{self, BufRead as _, BufReader, Write as _},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::Arc,
    thread,
};

type Files = Vec<(String, Vec<u8>)>;

/// Runs until `tuxsculpt` ends.
pub(super) struct Server {
    addresses: Vec<String>,
}

impl Server {
    /// Offers `files`, each with its name and contents, to programs on this computer.
    pub(super) fn start(files: Vec<(&str, Vec<u8>)>) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        // Other users of this computer can't guess the address. The config may have a password hash.
        let secret = RandomState::new().hash_one(port);
        let files: Files = files
            .into_iter()
            .map(|(name, bytes)| (format!("/{secret:016x}/{name}"), bytes))
            .collect();
        let addresses = files
            .iter()
            .map(|(path, _)| format!("http://127.0.0.1:{port}{path}"))
            .collect();
        let files = Arc::new(files);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let files = Arc::clone(&files);
                // A client that goes away early tries again by itself.
                thread::spawn(move || serve(&stream, &files));
            }
        });
        Ok(Self { addresses })
    }

    pub(super) fn addresses(&self) -> &[String] {
        &self.addresses
    }
}

/// Answers the requests of a connection until it's closed.
fn serve(stream: &TcpStream, files: &Files) -> io::Result<()> {
    let mut lines = BufReader::new(stream).lines();
    let mut stream = stream;
    while let Some(request) = lines.next().transpose()? {
        let mut range = None;
        for line in lines.by_ref() {
            let line = line?.to_ascii_lowercase();
            if line.is_empty() {
                break;
            }
            range = range.or_else(|| parse_range(line.strip_prefix("range:")?));
        }
        let mut words = request.split(' ');
        let method = words.next().unwrap_or_default();
        let path = words.next().unwrap_or_default();
        let path = path.split('?').next().unwrap_or_default();
        let file = files.iter().find(|(name, _)| name == path);
        let Some((_, bytes)) = file else {
            write!(
                stream,
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n"
            )?;
            continue;
        };
        let size = bytes.len();
        let part = range.map(|(first, last)| first..last.saturating_add(1).min(size));
        let body = match &part {
            Some(part) => bytes.get(part.clone()).unwrap_or_default(),
            None => bytes,
        };
        match part.filter(|_| !body.is_empty()) {
            Some(part) => write!(
                stream,
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {}-{}/{size}\r\n",
                part.start,
                part.end - 1
            )?,
            None if range.is_some() => {
                write!(stream, "HTTP/1.1 416 Range Not Satisfiable\r\n")?;
            }
            None => write!(stream, "HTTP/1.1 200 OK\r\n")?,
        }
        write!(stream, "Content-Length: {}\r\n\r\n", body.len())?;
        if method != "HEAD" {
            stream.write_all(body)?;
        }
    }
    Ok(())
}

/// Reads the first and last byte of ` bytes=0-1023`.
fn parse_range(value: &str) -> Option<(usize, usize)> {
    let (first, last) = value.trim().strip_prefix("bytes=")?.split_once('-')?;
    Some((first.parse().ok()?, last.parse().unwrap_or(usize::MAX)))
}

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use super::*;

    /// Sends requests over 1 connection and returns everything that comes back.
    fn ask(address: &str, requests: &[(&str, &str)]) -> String {
        let address = address.strip_prefix("http://").unwrap();
        let (host, path) = address.split_once('/').unwrap();
        let mut stream = TcpStream::connect(host).unwrap();
        for (method, header) in requests {
            write!(
                stream,
                "{method} /{path} HTTP/1.1\r\nHost: x\r\n{header}\r\n"
            )
            .unwrap();
        }
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        answer
    }

    #[test]
    fn files_are_read_in_parts_over_one_connection() {
        let server = Server::start(vec![("a.json", b"0123456789".to_vec())]).unwrap();
        let [address] = server.addresses() else {
            panic!("1 file has 1 address");
        };
        assert!(address.ends_with("/a.json"), "{address}");
        let answer = ask(
            address,
            &[
                ("HEAD", ""),
                ("GET", "Range: bytes=0-3\r\n"),
                ("GET", "Range: bytes=8-99\r\n"),
            ],
        );
        assert_eq!(
            answer,
            "HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n\
             HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-3/10\r\nContent-Length: 4\r\n\r\n0123\
             HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 8-9/10\r\nContent-Length: 2\r\n\r\n89"
        );
        // The last try of Asahi's installer adds a number, against caches.
        assert!(ask(&format!("{address}?0.5"), &[("GET", "")]).ends_with("\r\n\r\n0123456789"));
        let past = ask(address, &[("GET", "Range: bytes=10-12\r\n")]);
        assert!(past.starts_with("HTTP/1.1 416 "), "{past}");
    }

    #[test]
    fn nothing_else_is_offered() {
        let server = Server::start(vec![("a.json", b"0123456789".to_vec())]).unwrap();
        let host = server.addresses()[0].split('/').nth(2).unwrap().to_owned();
        for path in ["a.json", "", "../a.json"] {
            let answer = ask(&format!("http://{host}/{path}"), &[("GET", "")]);
            assert!(answer.starts_with("HTTP/1.1 404 "), "{answer}");
        }
    }
}
