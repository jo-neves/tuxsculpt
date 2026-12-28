//! A release on this computer, signed with its own key.

use std::{
    fmt::Write as _,
    io::{BufRead as _, BufReader, Cursor, Write as _},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
};

use minisign::{KeyAlgorithm, KeyPair};
use sha2::{Digest as _, Sha256};

type Files = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

pub struct Release {
    /// Where the files are.
    pub address: String,
    /// The public key, as Base64.
    pub key: String,
    files: Files,
    asked_for: Arc<Mutex<Vec<String>>>,
}

impl Release {
    /// Offers `files` with a signed list of their hashes, as tuxsculpt's `version` does.
    pub fn new(version: &str, files: &[(&str, &[u8])]) -> Self {
        let mut list = String::new();
        for (name, bytes) in files {
            for byte in Sha256::digest(bytes) {
                write!(list, "{byte:02x}").unwrap();
            }
            writeln!(list, "  {name}").unwrap();
        }
        let pair = KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519).unwrap();
        let comment = format!("tuxsculpt {version}");
        let signature =
            minisign::sign(None, &pair.sk, Cursor::new(&list), Some(&comment), None).unwrap();
        let mut offered: Vec<_> = files
            .iter()
            .map(|(name, bytes)| ((*name).to_owned(), bytes.to_vec()))
            .collect();
        offered.push(("checksums.txt".to_owned(), list.into_bytes()));
        offered.push((
            "checksums.txt.minisig".to_owned(),
            signature.into_string().into_bytes(),
        ));

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let files: Files = Arc::new(Mutex::new(offered));
        let asked_for = Arc::new(Mutex::new(Vec::new()));
        let (shared, asked) = (Arc::clone(&files), Arc::clone(&asked_for));
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                answer(stream, &shared, &asked);
            }
        });
        Self {
            address,
            key: pair.pk.to_base64(),
            files,
            asked_for,
        }
    }

    /// Changes a file without signing it again.
    pub fn replace(&self, name: &str, bytes: &[u8]) {
        let mut files = self.files.lock().unwrap();
        let file = files.iter_mut().find(|(file, _)| file == name).unwrap();
        file.1 = bytes.to_vec();
    }

    /// Returns the names that were downloaded, in order.
    pub fn asked_for(&self) -> Vec<String> {
        self.asked_for.lock().unwrap().clone()
    }
}

/// Answers 1 request, and closes the connection.
fn answer(mut stream: TcpStream, files: &Files, asked_for: &Mutex<Vec<String>>) {
    let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
    let request = lines.next().unwrap().unwrap();
    // A connection that's closed before everything was read can lose the answer.
    while lines.next().is_some_and(|line| !line.unwrap().is_empty()) {}
    let name = request.split(' ').nth(1).unwrap().trim_start_matches('/');
    asked_for.lock().unwrap().push(name.to_owned());
    let files = files.lock().unwrap();
    let (status, bytes) = files
        .iter()
        .find(|(file, _)| file == name)
        .map_or(("404 Not Found", &[][..]), |(_, bytes)| ("200 OK", bytes));
    let size = bytes.len();
    let head = format!("HTTP/1.1 {status}\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n");
    // tuxsculpt can stop early, when it knows enough.
    let _ = stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(bytes));
}
