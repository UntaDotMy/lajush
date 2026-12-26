//! `websearch`: searches the web and prints what it finds, one numbered
//! result per title, with its address and description.
//!
//! The results come from Marginalia Search's API
//! (<https://about.marginalia-search.com/article/api/>): no account is
//! needed, as its shared key `public` serves anyone, but that key is shared
//! by everyone using it and is often over its limit (HTTP 429 or 503). A key
//! of one's own, free for non-commercial use (by mail to
//! contact@marginalia-search.com), goes in `MARGINALIA_API_KEY`. Results
//! under the free keys are licensed CC-BY-NC-SA 4.0, which the last line
//! names, as the answer gives it.
//!
//! `LAJUSH_WEBSEARCH_URL` replaces the endpoint (by default
//! `https://api2.marginalia-search.com/search`); the query, `count` and the
//! `API-Key` header are sent as Marginalia's API takes them. Requests go
//! through `fetch`'s client ([`crate::fetch::get`]): WinHTTP on Windows,
//! ureq on Linux.

use crate::tool::{Io, tool};
use std::io::Write as _;

tool!(Websearch, "websearch", "search the web (Marginalia Search) and print its results", run);

const USAGE: &str = "usage: websearch [-n N] QUERY...";
const ENDPOINT: &str = "https://api2.marginalia-search.com/search";
const MAX_BYTES: usize = 4 << 20;
const TIMEOUT_MS: i32 = 30_000;

/// Status 2 for a bad command line, 1 for a search that failed or found nothing. @param io: its streams. @param args: its arguments.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let (count, words) = match parse(args) {
        Ok(parsed) => parsed,
        Err(message) => {
            if !message.is_empty() {
                io.complain("websearch", &message);
            }
            let _ = writeln!(io.err, "{USAGE}");
            return 2;
        }
    };
    let query = words.join(" ");
    let endpoint = io.env("LAJUSH_WEBSEARCH_URL").filter(|u| !u.is_empty()).unwrap_or_else(|| ENDPOINT.to_owned());
    let key = io.env("MARGINALIA_API_KEY").filter(|k| !k.is_empty()).unwrap_or_else(|| "public".to_owned());
    let address = format!("{endpoint}?query={}&count={count}", encode(&query));
    let answer = crate::fetch::parse_url(&address).and_then(|url| {
        let addresses = crate::hosts::addresses(&url.host, url.port);
        crate::fetch::get(&url, &addresses, &[format!("API-Key: {key}")], MAX_BYTES, TIMEOUT_MS)
    });
    let response = match answer {
        Ok(r) => r,
        Err(message) => {
            io.complain("websearch", &format!("{endpoint}: {message}"));
            return 1;
        }
    };
    if response.status != 200 {
        let busy = if matches!(response.status, 429 | 503) && key == "public" {
            "; the shared key 'public' is over its limit: try again in a minute, or set MARGINALIA_API_KEY to a key of your own"
        } else {
            ""
        };
        io.complain("websearch", &format!("HTTP {} {}{busy}", response.status, response.reason));
        return 1;
    }
    match results(&response.body) {
        Ok((found, _)) if found.is_empty() => {
            io.complain("websearch", &format!("nothing found for '{query}'"));
            1
        }
        Ok((found, license)) => {
            for (n, r) in found.iter().enumerate() {
                let _ = writeln!(io.out, "{}. {}\n   {}", n + 1, r.title, r.url);
                if !r.description.is_empty() {
                    let _ = writeln!(io.out, "   {}", r.description);
                }
            }
            let license = license.map(|l| format!(", {l}")).unwrap_or_default();
            let _ = writeln!(io.out, "[results from Marginalia Search{license}]");
            0
        }
        Err(message) => {
            io.complain("websearch", &format!("the answer is not Marginalia's: {message}"));
            1
        }
    }
}

/// The result count (1 to 100, 10 by default) and the query's words. An
/// empty error means the usage alone is to be shown.
fn parse<'a>(args: &[&'a str]) -> Result<(u32, Vec<&'a str>), String> {
    let mut count = 10;
    let mut words = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "-n" => {
                i += 1;
                let text = args.get(i).ok_or("-n needs a number")?;
                count = text.parse().ok().filter(|n| (1..=100).contains(n)).ok_or_else(|| format!("-n takes 1 to 100, not '{text}'"))?;
            }
            "--" => {
                words.extend_from_slice(&args[i + 1..]);
                break;
            }
            arg if arg.starts_with('-') && arg.len() > 1 => return Err(format!("unknown option '{arg}'")),
            word => words.push(word),
        }
        i += 1;
    }
    if words.is_empty() {
        return Err(String::new());
    }
    Ok((count, words))
}

/// `text` for a URL's query: letters, digits and `-._~` kept, a space as
/// `+`, every other byte as `%XX`.
fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

struct Found {
    title: String,
    url: String,
    description: String,
}

/// The results of Marginalia's answer, `{"license": …, "results": [{"url",
/// "title", "description"}, …]}`, each text on one line, and its license.
fn results(body: &[u8]) -> Result<(Vec<Found>, Option<String>), String> {
    let answer: serde_json::Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    let list = answer.get("results").and_then(serde_json::Value::as_array).ok_or("it has no results list")?;
    let text = |r: &serde_json::Value, field: &str| {
        r.get(field).and_then(serde_json::Value::as_str).unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let found = list
        .iter()
        .map(|r| Found { title: text(r, "title"), url: text(r, "url"), description: text(r, "description") })
        .filter(|f| !f.url.is_empty())
        .collect();
    let license = answer.get("license").and_then(serde_json::Value::as_str).filter(|l| !l.is_empty()).map(str::to_owned);
    Ok((found, license))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_are_encoded_for_a_url() {
        assert_eq!(encode("rust tokio"), "rust+tokio");
        assert_eq!(encode("a&b=c/d?"), "a%26b%3Dc%2Fd%3F");
        assert_eq!(encode("é"), "%C3%A9");
        assert_eq!(encode("A-z_0.9~"), "A-z_0.9~");
    }

    #[test]
    fn the_command_line_gives_a_count_and_words() {
        assert_eq!(parse(&["rust", "tokio"]), Ok((10, vec!["rust", "tokio"])));
        assert_eq!(parse(&["-n", "3", "rust"]), Ok((3, vec!["rust"])));
        assert_eq!(parse(&["--", "-n"]), Ok((10, vec!["-n"])));
        assert_eq!(parse(&["-n", "0", "x"]), Err("-n takes 1 to 100, not '0'".to_owned()));
        assert_eq!(parse(&["-n", "101", "x"]), Err("-n takes 1 to 100, not '101'".to_owned()));
        assert_eq!(parse(&["-n"]), Err("-n needs a number".to_owned()));
        assert_eq!(parse(&["-x", "y"]), Err("unknown option '-x'".to_owned()));
        assert_eq!(parse(&[]), Err(String::new()));
    }

    #[test]
    fn results_are_read_from_the_answer() {
        let body = br#"{"query":"q","license":"CC-BY-NC-SA 4.0","results":[
            {"url":"https://a.example/","title":"A\n title","description":"one\ttwo"},
            {"url":"","title":"no address"},
            {"url":"https://b.example/","title":"B"}]}"#;
        let (found, license) = results(body).unwrap();
        let rows: Vec<(&str, &str, &str)> = found.iter().map(|f| (f.title.as_str(), f.url.as_str(), f.description.as_str())).collect();
        assert_eq!(rows, [("A title", "https://a.example/", "one two"), ("B", "https://b.example/", "")]);
        assert_eq!(license.as_deref(), Some("CC-BY-NC-SA 4.0"));
        assert_eq!(results(b"{}").err().as_deref(), Some("it has no results list"));
    }
}
