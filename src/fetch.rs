//! `fetch URL`: reads a web page with lajush's own client (on Windows WinHTTP, which Windows has built in: TLS, proxies and compressed answers come with it; elsewhere ureq, see `get`) and shows HTML as markdown ([`crate::html`]), other text as it is. No outside service is asked anything.
//! It follows up to 10 redirects itself, so each address is checked: private and link-local addresses (10/8, 172.16/12, 192.168/16, 169.254/16, 100.64/10, fc00::/7, fe80::/10) are refused; this machine's own (127/8, ::1) is allowed, for servers it runs. A name is checked as it resolves when asked. Off Windows the client then connects to the addresses checked; WinHTTP resolves the name again. A page's markdown up to 3 KiB is shown whole; a longer one as a map of its headings with their line numbers ([`crate::outline`]), so that only the part needed is read: `--section TEXT` (the part under the first heading holding TEXT), `--find TEXT` (the lines holding it), `--query WORDS` (the parts most about those words, best first), `--lines A-B`, or `--full` (all of it). Other text is shown whole unless one of these is given. A page answered 200 is kept an hour (see [`KEEP`]), so reading its parts one after another asks its server once; `--fresh` asks again, and a page its server says is unchanged (by its `ETag`) is read from the copy kept. Of an HTML page only its content is shown: its main element when it has one, its menus, banners and side bars left out ([`crate::html::to_markdown`]); `--whole-page` shows all of it. Options: `-o FILE` (save the answer as it came), `--raw` (no markdown), `-H 'Name: value'`, `--max-bytes N` (default 10 MiB), `--timeout S` (default 30). Status: 0; 22 for an HTTP error (as `curl -f`), its body still shown; 1 when it cannot be read or the part asked for is not there; 2 for a bad command line.

use std::io::Write;
use std::net::{IpAddr, SocketAddr};

use crate::tool::{Io, tool};

tool!(Fetch, "fetch", "read a web page as markdown", run);

const USAGE: &str = "usage: fetch [-o FILE] [--raw] [--whole-page] [--fresh] [-H 'Name: value'] [--max-bytes N] [--timeout S] [--section TEXT | --find TEXT | --query WORDS | --lines A-B | --full] URL";

/// An answer.
#[derive(Clone)]
pub(crate) struct Response {
    pub status: u32,
    pub reason: String,
    pub content_type: String,
    pub location: Option<String>,
    /// The `ETag` header: the page's version, asked about with
    /// `If-None-Match` when the page is kept.
    pub etag: Option<String>,
    pub body: Vec<u8>,
}

/// A URL split for WinHTTP.
#[derive(Debug, PartialEq)]
pub(crate) struct Url {
    pub https: bool,
    pub host: String,
    pub port: u16,
    /// Path and query, starting with `/`.
    pub path: String,
}

/// Splits an `http`/`https` URL; `Err` says why it cannot be fetched.
pub(crate) fn parse_url(url: &str) -> Result<Url, String> {
    let (scheme, rest) = url.split_once("://").ok_or("only http and https URLs can be fetched")?;
    let https = match scheme.to_ascii_lowercase().as_str() {
        "https" => true,
        "http" => false,
        _ => return Err("only http and https URLs can be fetched".to_owned()),
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let path = path.split('#').next().unwrap_or("");
    let path = if path.is_empty() {
        "/".to_owned()
    } else if path.starts_with('?') {
        format!("/{path}")
    } else {
        path.to_owned()
    };
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (h, after) = v6.split_once(']').ok_or("a bad IPv6 address")?;
        (h.to_owned(), after.strip_prefix(':').map(str::to_owned))
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_owned(), Some(p.to_owned())),
            None => (authority.to_owned(), None),
        }
    };
    if host.is_empty() {
        return Err("no host in the URL".to_owned());
    }
    let port = match port {
        Some(p) => p.parse().map_err(|_| format!("a bad port: {p}"))?,
        None if https => 443,
        None => 80,
    };
    Ok(Url { https, host, port, path })
}

/// Whether `ip` is private or link-local (this machine's own is not).
pub(crate) fn private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 10
                || (o[0] == 172 && (16..32).contains(&o[1]))
                || (o[0] == 192 && o[1] == 168)
                || (o[0] == 169 && o[1] == 254)
                || (o[0] == 100 && (64..128).contains(&o[1]))
                || o[0] == 0
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return private(IpAddr::V4(v4));
            }
            let first = v6.segments()[0];
            (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

/// Where a redirect leads, as a whole address. @param current: the page that redirects. @param location: where to, as it says.
fn redirect_target(current: &str, location: &str) -> String {
    crate::html::resolve(current, location).unwrap_or_else(|| location.to_owned())
}

struct Options {
    url: Option<String>,
    output: Option<String>,
    raw: bool,
    /// The whole page, menus, banners and side bars too ([`crate::html::to_markdown`]).
    whole_page: bool,
    /// Ask the server even when the page was kept less than [`KEEP`] ago.
    fresh: bool,
    headers: Vec<String>,
    max_bytes: usize,
    timeout_ms: i32,
    /// The part of the page to show ([`crate::outline`]).
    ask: crate::outline::Ask,
}

fn parse(args: &[&str]) -> Result<Options, String> {
    let mut o = Options {
        url: None,
        output: None,
        raw: false,
        whole_page: false,
        fresh: false,
        headers: Vec::new(),
        max_bytes: 10 << 20,
        timeout_ms: 30_000,
        ask: crate::outline::Ask::default(),
    };
    let mut i = 0;
    while i < args.len() {
        if o.ask.take(args, &mut i)? {
            continue;
        }
        let a = args[i];
        i += 1;
        let mut value = || -> Result<String, String> {
            i += 1;
            args.get(i - 1).map(|s| (*s).to_owned()).ok_or_else(|| format!("option '{a}' needs a value"))
        };
        match a {
            "-o" | "--output" => o.output = Some(value()?),
            "--raw" => o.raw = true,
            "--whole-page" => o.whole_page = true,
            "--fresh" => o.fresh = true,
            "-H" | "--header" => o.headers.push(value()?),
            "--max-bytes" => o.max_bytes = value()?.parse().map_err(|_| "--max-bytes takes a number".to_owned())?,
            "--timeout" => {
                let secs: u32 = value()?.parse().map_err(|_| "--timeout takes seconds".to_owned())?;
                o.timeout_ms = i32::try_from(u64::from(secs) * 1000).unwrap_or(i32::MAX);
            }
            _ if a.starts_with('-') && a.len() > 1 => return Err(format!("unknown option '{a}'")),
            _ if o.url.is_none() => o.url = Some(a.to_owned()),
            _ => return Err(format!("one URL at a time: '{a}'")),
        }
    }
    Ok(o)
}

/// Runs `fetch`. @param io: its streams. @param args: its arguments. @returns its status.
fn run(io: &mut Io, args: &[&str]) -> u8 {
    let o = match parse(args) {
        Ok(o) => o,
        Err(message) => {
            io.complain("fetch", &message);
            let _ = writeln!(io.err, "{USAGE}");
            return 2;
        }
    };
    let Some(mut url) = o.url.clone() else {
        let _ = writeln!(io.err, "{USAGE}");
        return 2;
    };
    let key = crate::update::sha256_hex(format!("{url}\n{}", o.headers.join("\n")).as_bytes());
    let kept = read_kept(&key);
    if let Some(k) = kept.as_ref().filter(|k| !o.fresh && k.age < KEEP) {
        let (url, response) = (k.url.clone(), k.response.clone());
        return show(io, &o, &url, response);
    }
    let mut headers = o.headers.clone();
    if let Some(tag) = kept.as_ref().and_then(|k| k.response.etag.as_ref()) {
        headers.push(format!("If-None-Match: {tag}"));
    }
    let mut hops = 0;
    let response = loop {
        let parsed = match parse_url(&url) {
            Ok(p) => p,
            Err(message) => {
                io.complain("fetch", &format!("{url}: {message}"));
                return 2;
            }
        };
        let addresses = crate::hosts::addresses(&parsed.host, parsed.port);
        if let Some(ip) = addresses.iter().map(SocketAddr::ip).find(|ip| private(*ip)) {
            io.complain("fetch", &format!("{url}: refusing a private address ({ip})"));
            return 1;
        }
        let response = match get(&parsed, &addresses, &headers, o.max_bytes, o.timeout_ms) {
            Ok(r) => r,
            Err(message) => {
                io.complain("fetch", &format!("{url}: {message}"));
                return 1;
            }
        };
        match (&response.location, response.status) {
            (Some(_), 301 | 302 | 303 | 307 | 308) if hops == 10 => {
                io.complain("fetch", &format!("{url}: more than 10 redirects"));
                return 1;
            }
            (Some(location), 301 | 302 | 303 | 307 | 308) => {
                url = redirect_target(&url, location);
                hops += 1;
            }
            _ => break response,
        }
    };
    match kept {
        Some(k) if response.status == 304 => {
            keep(&key, &k.url, &k.response);
            show(io, &o, &k.url, k.response)
        }
        _ => {
            if response.status == 200 {
                keep(&key, &url, &response);
            }
            show(io, &o, &url, response)
        }
    }
}

/// How long a page is kept and shown again without asking its server;
/// after that, or with `--fresh`, the server is asked, and a page unchanged
/// since (by its `ETag`) is still read from the copy kept.
const KEEP: std::time::Duration = std::time::Duration::from_secs(3600);

/// A page kept from an earlier `fetch`, and how long ago it was kept.
struct Kept {
    url: String,
    response: Response,
    age: std::time::Duration,
}

/// Where pages are kept: `lajush-fetch` in the temporary folder, as
/// `KEY.meta` (the page's address after redirects, its type and its
/// `ETag`, one to a line) and `KEY.body`, KEY the SHA-256 of the address
/// asked for and the headers sent.
fn kept_path(key: &str, ext: &str) -> std::path::PathBuf {
    std::env::temp_dir().join("lajush-fetch").join(format!("{key}.{ext}"))
}

/// The page kept under `key`, if any.
fn read_kept(key: &str) -> Option<Kept> {
    let meta_path = kept_path(key, "meta");
    let meta = std::fs::read_to_string(&meta_path).ok()?;
    let age = std::fs::metadata(&meta_path).ok()?.modified().ok()?.elapsed().unwrap_or_default();
    let mut lines = meta.lines();
    let (url, content_type) = (lines.next()?.to_owned(), lines.next()?.to_owned());
    let etag = lines.next().filter(|e| !e.is_empty()).map(str::to_owned);
    let body = std::fs::read(kept_path(key, "body")).ok()?;
    let response = Response { status: 200, reason: "OK".to_owned(), content_type, location: None, etag, body };
    Some(Kept { url, response, age })
}

/// Keeps `response` (an answer to `url`) under `key`, its age starting
/// now. The body is written first, so a meta file always has its body.
/// A page that cannot be kept is fetched again next time: nothing fails.
fn keep(key: &str, url: &str, response: &Response) {
    let meta = format!("{url}\n{}\n{}\n", response.content_type, response.etag.as_deref().unwrap_or(""));
    let _ = std::fs::create_dir_all(kept_path(key, "body").parent().unwrap_or(std::path::Path::new(".")));
    let _ = std::fs::write(kept_path(key, "body"), &response.body).and_then(|()| std::fs::write(kept_path(key, "meta"), meta));
}

/// Shows an answer as the options ask: saved with `-o`, HTML as markdown, other text as it is.
/// @param io: the command's files. @param o: the options. @param url: what was asked. @param response: the answer.
fn show(io: &mut Io, o: &Options, url: &str, response: Response) -> u8 {
    let failed = response.status >= 400;
    if failed {
        io.complain("fetch", &format!("{url}: HTTP {} {}", response.status, response.reason));
    }
    if let Some(file) = &o.output {
        if let Err(e) = io.create(file).and_then(|mut to| to.write_all(&response.body)) {
            io.complain_io("fetch", file, &e);
            return 1;
        }
        return if failed { 22 } else { 0 };
    }
    let kind = response.content_type.to_ascii_lowercase();
    let shown = if !o.raw && (kind.contains("html") || (kind.is_empty() && looks_like_html(&response.body))) {
        let markdown = crate::html::to_markdown(&String::from_utf8_lossy(&response.body), url, o.whole_page);
        crate::outline::show(&markdown, crate::outline::Kind::Markdown, &o.ask).map(String::into_bytes)
    } else if (is_text(&kind, &response.body) || o.raw) && o.ask.any() {
        crate::outline::show(&String::from_utf8_lossy(&response.body), crate::outline::Kind::Code, &o.ask).map(String::into_bytes)
    } else if is_text(&kind, &response.body) || o.raw {
        Ok(response.body)
    } else {
        io.complain("fetch", &format!("{url}: {} bytes of {kind}, not text; save it with -o FILE", response.body.len()));
        return 1;
    };
    let text = match shown {
        Ok(text) => text,
        Err(message) => {
            io.complain("fetch", &format!("{url}: {message}"));
            return 1;
        }
    };
    if let Err(e) = io.out.write_all(&text) {
        return if crate::tool::broken_pipe(&e) { crate::builtin_io::BROKEN_PIPE_STATUS } else { 1 };
    }
    if failed { 22 } else { 0 }
}

fn looks_like_html(body: &[u8]) -> bool {
    let start = String::from_utf8_lossy(&body[..body.len().min(512)]).to_ascii_lowercase();
    start.contains("<html") || start.contains("<!doctype html")
}

fn is_text(kind: &str, body: &[u8]) -> bool {
    kind.starts_with("text/")
        || ["json", "xml", "javascript", "yaml", "toml", "csv", "x-sh"].iter().any(|k| kind.contains(k))
        || (kind.is_empty() && !body[..body.len().min(4096)].contains(&0))
}

/// Asks a server for a page. @param url: the page. @param _addresses: where its host is, which WinHTTP finds out itself. @param headers: what to send besides the usual. @param max_bytes: the longest answer to take. @param timeout_ms: how long to wait.
#[cfg(windows)]
pub(crate) fn get(url: &Url, _addresses: &[SocketAddr], headers: &[String], max_bytes: usize, timeout_ms: i32) -> Result<Response, String> {
    winhttp::get(url, headers, max_bytes, timeout_ms)
}

/// The most addresses that the client takes for a host.
#[cfg(not(windows))]
const ADDRESSES: usize = 16;

/// Tells the client where hosts are: the one asked for is where it was found and checked, and a proxy is looked up.
#[cfg(not(windows))]
#[derive(Debug)]
struct Whereabouts {
    host: String,
    addresses: Vec<SocketAddr>,
}

#[cfg(not(windows))]
impl ureq::unversioned::resolver::Resolver for Whereabouts {
    /// The addresses that were checked. @param uri: the address asked for. @param config: the client's settings. @param _timeout: how long it may take.
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        _timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let host = uri.host().unwrap_or_default();
        let port = uri.port_u16().unwrap_or(if uri.scheme_str() == Some("https") { 443 } else { 80 });
        let found = if host == self.host { self.addresses.clone() } else { crate::hosts::addresses(host, port) };
        let mut wanted = self.empty();
        config.ip_family().keep_wanted(found.into_iter()).take(ADDRESSES).for_each(|address| wanted.push(address));
        if wanted.is_empty() { Err(ureq::Error::HostNotFound) } else { Ok(wanted) }
    }
}

/// Off Windows, the request goes through ureq (rustls, with Mozilla's root certificates from webpki-roots, and gzip): Linux has no HTTP client built in that every machine is sure to hold. As with WinHTTP, it follows no redirect itself (each is checked here) and an HTTP error status is an answer, not a failure. The library that enciphers is told to look at the processor first, for its build leaves that to whoever uses it (`.cargo/config.toml`).
/// @param url: the page. @param addresses: where its host is. @param headers: what to send besides the usual. @param max_bytes: the longest answer to take. @param timeout_ms: how long to wait.
#[cfg(not(windows))]
pub(crate) fn get(url: &Url, addresses: &[SocketAddr], headers: &[String], max_bytes: usize, timeout_ms: i32) -> Result<Response, String> {
    aws_lc_rs::init();
    let host = if url.host.contains(':') { format!("[{}]", url.host) } else { url.host.clone() };
    let address = format!("{}://{host}:{}{}", if url.https { "https" } else { "http" }, url.port, url.path);
    let config = ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(std::time::Duration::from_millis(u64::try_from(timeout_ms).unwrap_or(30_000))))
        .user_agent(concat!("lajush-fetch/", env!("CARGO_PKG_VERSION")))
        .build();
    let whereabouts = Whereabouts { host: host.clone(), addresses: addresses.to_vec() };
    let agent = ureq::Agent::with_parts(config, ureq::unversioned::transport::DefaultConnector::default(), whereabouts);
    let mut request = agent.get(&address);
    for header in headers {
        let (name, value) = header.split_once(':').ok_or_else(|| format!("a header is 'Name: value', not '{header}'"))?;
        request = request.header(name.trim(), value.trim());
    }
    let mut answer = request.call().map_err(|e| e.to_string())?;
    let status = answer.status();
    let header = |name: &str| answer.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
    let (content_type, location, etag) = (header("content-type").unwrap_or_default(), header("location"), header("etag"));
    let body = match answer.body_mut().with_config().limit(max_bytes as u64).read_to_vec() {
        Ok(body) => body,
        Err(ureq::Error::BodyExceedsLimit { .. }) => return Err(format!("the answer is over {max_bytes} bytes (--max-bytes)")),
        Err(e) => return Err(format!("the answer stopped: {e}")),
    };
    Ok(Response {
        status: u32::from(status.as_u16()),
        reason: status.canonical_reason().unwrap_or_default().to_owned(),
        content_type,
        location,
        etag,
        body,
    })
}

#[cfg(windows)]
mod winhttp {
    use std::ffi::c_void;

    use windows_sys::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_DECOMPRESSION, WINHTTP_OPTION_REDIRECT_POLICY,
        WINHTTP_QUERY_CONTENT_TYPE, WINHTTP_QUERY_ETAG, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE,
        WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
        WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
    };

    use super::{Response, Url};

    /// `WINHTTP_QUERY_STATUS_TEXT`.
    const QUERY_STATUS_TEXT: u32 = 20;
    /// `WINHTTP_OPTION_REDIRECT_POLICY_NEVER`: redirects come back to us.
    const REDIRECT_POLICY_NEVER: u32 = 0;
    /// `WINHTTP_DECOMPRESSION_FLAG_GZIP | WINHTTP_DECOMPRESSION_FLAG_DEFLATE`.
    const DECOMPRESS_ALL: u32 = 3;

    /// A WinHTTP handle, closed when dropped.
    struct Handle(*mut c_void);

    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: the handle came from WinHTTP and is closed once.
                unsafe { WinHttpCloseHandle(self.0) };
            }
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    fn last_error(what: &str) -> String {
        let e = std::io::Error::last_os_error();
        match e.raw_os_error() {
            Some(12002) => format!("{what}: timed out"),
            Some(12007) => format!("{what}: the host name could not be resolved"),
            Some(12029) => format!("{what}: could not connect"),
            Some(12175) => format!("{what}: a secure connection could not be made"),
            _ => format!("{what}: {e}"),
        }
    }

    fn header_text(request: &Handle, which: u32) -> Option<String> {
        let mut len: u32 = 0;
        // SAFETY: a size query with no buffer; WinHTTP sets `len`.
        unsafe { WinHttpQueryHeaders(request.0, which, std::ptr::null(), std::ptr::null_mut(), &mut len, std::ptr::null_mut()) };
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u16; (len as usize).div_ceil(2) + 1];
        let mut bytes = u32::try_from(buf.len() * 2).ok()?;
        let target = buf.as_mut_ptr().cast();
        // SAFETY: `target` holds `bytes` bytes.
        let ok = unsafe { WinHttpQueryHeaders(request.0, which, std::ptr::null(), target, &mut bytes, std::ptr::null_mut()) };
        (ok != 0).then(|| String::from_utf16_lossy(&buf[..bytes as usize / 2]))
    }

    pub(super) fn get(url: &Url, headers: &[String], max_bytes: usize, timeout_ms: i32) -> Result<Response, String> {
        let agent = wide(concat!("lajush-fetch/", env!("CARGO_PKG_VERSION")));
        let (no_proxy, no_bypass) = (std::ptr::null(), std::ptr::null());
        // SAFETY: plain arguments; the result is checked.
        let session = Handle(unsafe { WinHttpOpen(agent.as_ptr(), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, no_proxy, no_bypass, 0) });
        if session.0.is_null() {
            return Err(last_error("cannot start WinHTTP"));
        }
        // SAFETY: the session handle is open.
        unsafe { WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms) };
        let host = wide(&url.host);
        // SAFETY: the session is open; `host` ends with a NUL.
        let connection = Handle(unsafe { WinHttpConnect(session.0, host.as_ptr(), url.port, 0) });
        if connection.0.is_null() {
            return Err(last_error("cannot connect"));
        }
        let verb = wide("GET");
        let path = wide(&url.path);
        let flags = if url.https { WINHTTP_FLAG_SECURE } else { 0 };
        // SAFETY: the connection is open; the strings end with a NUL.
        let request = Handle(unsafe {
            WinHttpOpenRequest(connection.0, verb.as_ptr(), path.as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null(), flags)
        });
        if request.0.is_null() {
            return Err(last_error("cannot make the request"));
        }
        let never = REDIRECT_POLICY_NEVER;
        let decompress = DECOMPRESS_ALL;
        // SAFETY: the request is open; each option takes a u32. Redirects
        // must come back here, so each address is checked: a failure to say
        // so stops the request. Decompression failing leaves plain answers.
        if unsafe { WinHttpSetOption(request.0, WINHTTP_OPTION_REDIRECT_POLICY, (&raw const never).cast(), 4) } == 0 {
            return Err(last_error("cannot keep redirects for checking"));
        }
        // SAFETY: as above.
        unsafe { WinHttpSetOption(request.0, WINHTTP_OPTION_DECOMPRESSION, (&raw const decompress).cast(), 4) };
        let mut extra = String::from("Accept: text/html,application/xhtml+xml,text/plain;q=0.9,*/*;q=0.8\r\n");
        for h in headers {
            extra.push_str(h);
            extra.push_str("\r\n");
        }
        let extra = wide(&extra);
        let extra_len = u32::try_from(extra.len() - 1).unwrap_or(0);
        // SAFETY: the request is open; `extra` holds `extra_len` UTF-16 units.
        let sent = unsafe { WinHttpSendRequest(request.0, extra.as_ptr(), extra_len, std::ptr::null(), 0, 0, 0) };
        if sent == 0 {
            return Err(last_error("cannot send the request"));
        }
        // SAFETY: the request was sent.
        if unsafe { WinHttpReceiveResponse(request.0, std::ptr::null_mut()) } == 0 {
            return Err(last_error("no answer"));
        }
        let mut status: u32 = 0;
        let mut size: u32 = 4;
        // SAFETY: `status` is a u32 of `size` bytes.
        unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                std::ptr::null(),
                (&raw mut status).cast(),
                &mut size,
                std::ptr::null_mut(),
            )
        };
        let reason = header_text(&request, QUERY_STATUS_TEXT).unwrap_or_default();
        let content_type = header_text(&request, WINHTTP_QUERY_CONTENT_TYPE).unwrap_or_default();
        let location = header_text(&request, WINHTTP_QUERY_LOCATION);
        let etag = header_text(&request, WINHTTP_QUERY_ETAG);
        let mut body = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let mut got: u32 = 0;
            let want = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            // SAFETY: `buf` holds `want` bytes; WinHTTP writes `got` of them.
            let ok = unsafe { WinHttpReadData(request.0, buf.as_mut_ptr().cast(), want, &mut got) };
            if ok == 0 {
                return Err(last_error("the answer stopped"));
            }
            if got == 0 {
                break;
            }
            body.extend_from_slice(&buf[..got as usize]);
            if body.len() > max_bytes {
                return Err(format!("the answer is over {max_bytes} bytes (--max-bytes)"));
            }
        }
        Ok(Response { status, reason, content_type, location, etag, body })
    }
}

#[cfg(test)]
mod tests {
    use super::{Url, parse_url, private};

    #[test]
    fn urls_split_for_the_request() {
        let u = parse_url("https://e.org/a?b=1#frag").unwrap();
        assert_eq!(u, Url { https: true, host: "e.org".into(), port: 443, path: "/a?b=1".into() });
        assert_eq!(parse_url("http://[::1]:8080").unwrap().port, 8080);
        assert_eq!(parse_url("http://h?q").unwrap().path, "/?q");
        assert!(parse_url("ftp://x/y").is_err());
    }

    #[test]
    fn private_addresses_are_known() {
        for ip in ["10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.169.254", "100.64.0.1", "fd00::1", "fe80::1", "::ffff:10.0.0.1"] {
            assert!(private(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["127.0.0.1", "::1", "8.8.8.8", "172.32.0.1", "2606:4700::1"] {
            assert!(!private(ip.parse().unwrap()), "{ip}");
        }
    }
}
