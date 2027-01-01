//! The one thing we take from an ordinary site: files with languages for translation. They go through a Tor exit, or
//! past Tor if the person wants it so, and only from the places named in the program; what has come is believed only by its hash.

use std::io::{Error, ErrorKind};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};

use crate::net::{Net, Stream};

/// A head longer than this is not an answer to us.
const MAX_HEAD: u64 = 16 << 10;
/// Whoever has not answered by then, has gone.
const WAIT: Duration = Duration::from_secs(60);

/// The rest of a file of `size` bytes from byte `from`, perhaps from a store that the site names.
pub async fn rest(
    net: &Net,
    (host, direct): (&str, bool),
    path: &str,
    from: u32,
    size: u32,
) -> std::io::Result<BufReader<Stream>> {
    let (head, answer) = ask(net, (host, direct), path, from).await?;
    let (head, answer) = match store(&head) {
        Some((host, path)) => ask(net, (&host, direct), &path, from).await?,
        None => (head, answer),
    };
    fits(&head, from, size).then_some(answer).ok_or_else(|| Error::from(ErrorKind::InvalidData))
}

/// The same words for everybody: nothing tells which system or language asks.
async fn ask(
    net: &Net,
    (host, direct): (&str, bool),
    path: &str,
    from: u32,
) -> std::io::Result<(Vec<u8>, BufReader<Stream>)> {
    let mut stream = net.site(host, direct).await?;
    let ask = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nAccept-Encoding: identity\r\nRange: bytes={from}-\r\nConnection: close\r\n\r\n"
    );
    let answered = async {
        stream.write_all(ask.as_bytes()).await?;
        stream.flush().await?;
        let mut answer = BufReader::new(stream);
        let (mut head, mut left) = (Vec::new(), MAX_HEAD);
        while !head.ends_with(b"\r\n\r\n") {
            left = left.checked_sub(1).ok_or(ErrorKind::InvalidData)?;
            head.push(answer.read_u8().await?);
        }
        Ok((head, answer))
    };
    tokio::time::timeout(WAIT, answered).await?
}

/// Hugging Face keeps large files in stores of its own. Nowhere else are we led.
fn store(head: &[u8]) -> Option<(String, String)> {
    let head = std::str::from_utf8(head).ok()?;
    let (first, others) = head.split_once("\r\n")?;
    let code = first.get(9..12)?;
    let to = others.lines().find_map(|line| {
        let (name, value) = line.split_once(": ")?;
        name.eq_ignore_ascii_case("location").then_some(value)
    })?;
    let (host, path) = to.strip_prefix("https://")?.split_once('/')?;
    let named = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '.';
    let known = host.ends_with(".hf.co") && host.chars().all(named);
    (["302", "307"].contains(&code) && known && path.chars().all(|c| c.is_ascii_graphic()))
        .then(|| (host.to_owned(), format!("/{path}")))
}

/// Whether what follows is exactly that rest, as it is.
fn fits(head: &[u8], from: u32, size: u32) -> bool {
    let head = String::from_utf8_lossy(head).to_ascii_lowercase();
    let (first, others) = head.split_once("\r\n").unwrap_or_default();
    let code = first.strip_prefix("http/1.1 ").and_then(|rest| rest.get(..3));
    let said = |name: &str| {
        let mut all = others.lines().filter_map(|line| line.split_once(':'));
        all.find(|(known, _)| *known == name).map(|(_, value)| value.trim().to_owned())
    };
    let plain = said("content-encoding").is_none_or(|how| how == "identity");
    let part = || {
        let last = size.checked_sub(1)?;
        Some(said("content-range")? == format!("bytes {from}-{last}/{size}"))
    };
    plain
        && said("transfer-encoding").is_none()
        && said("content-length") == size.checked_sub(from).map(|left| left.to_string())
        && match code {
            Some("206") => part() == Some(true),
            Some("200") => from == 0,
            _ => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_very_rest_is_taken() {
        let head = |code: &str, more: &str| format!("HTTP/1.1 {code}\r\n{more}\r\n\r\n");
        let fit = |head: &str, from| fits(head.as_bytes(), from, 100);
        let rest = "Content-Length: 60\r\nContent-Range: bytes 40-99/100";
        assert!(fit(&head("206 Partial Content", rest), 40));
        assert!(fit(&head("200 OK", "content-length: 100"), 0));
        for (code, more, from) in [
            ("200 OK", "Content-Length: 100", 40),
            ("200 OK", rest, 40),
            ("206 Partial Content", rest, 41),
            ("206 Partial Content", "Content-Length: 60", 40),
            ("206 Partial Content", "Content-Length: 60\r\nContent-Range: bytes 40-99/101", 40),
            ("206 Partial Content", &format!("{rest}\r\nContent-Encoding: gzip"), 40),
            ("206 Partial Content", &format!("{rest}\r\nTransfer-Encoding: chunked"), 40),
            ("200 OK", "", 0),
            ("416 Range Not Satisfiable", "Content-Range: bytes */100", 100),
            ("302 Found", "Location: https://x.example/", 0),
        ] {
            assert!(!fit(&head(code, more), from), "{code} {more} {from}");
        }
        assert!(!fit("", 0) && !fit("\r\n\r\n", 0) && !fit("HTTP/1.1 2", 0));
    }

    #[test]
    fn only_to_its_own_store_we_are_led() {
        let led = |code: &str, to: &str| {
            store(format!("HTTP/1.1 {code} Found\r\nDate: x\r\nLocation: {to}\r\n\r\n").as_bytes())
        };
        let to = "https://us.aws.cdn.hf.co/bridge/a?b=c%20d&e=~";
        let store = ("us.aws.cdn.hf.co".into(), "/bridge/a?b=c%20d&e=~".into());
        assert_eq!(led("302", to), Some(store));
        for (code, to) in [
            ("200", to),
            ("302", "http://us.aws.cdn.hf.co/a"),
            ("302", "https://x.example/a"),
            ("302", "https://x.example#.hf.co/a"),
            ("302", "https://me@a.hf.co/a"),
            ("302", "https://a.hf.co:444/a"),
            ("302", "https://a.hf.co"),
            ("302", "https://a.hf.co/a b"),
            ("302", "/a"),
        ] {
            assert_eq!(led(code, to), None, "{code} {to}");
        }
    }
}
