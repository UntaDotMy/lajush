//! The addresses of a host, as the system knows them.
//! On Linux the C library is linked in, and with it its own reading of `/etc/hosts` and of the name servers. Whom these do not know is looked up with the system's own `getent`, if the system has more to ask (`/etc/nsswitch.conf`: names of the local network, say).

use std::net::{IpAddr, SocketAddr, ToSocketAddrs};

/// The addresses of a host, or none when nobody knows it. @param host: its name or address, an IPv6 address with or without brackets. @param port: the port to put to each.
pub(crate) fn addresses(host: &str, port: u16) -> Vec<SocketAddr> {
    let host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    if let Ok(ip) = host.parse::<IpAddr>() {
        return vec![SocketAddr::new(ip, port)];
    }
    let found: Vec<SocketAddr> = (host, port).to_socket_addrs().map(Iterator::collect).unwrap_or_default();
    #[cfg(target_os = "linux")]
    if found.is_empty() {
        return linux::ask(host).into_iter().map(|ip| SocketAddr::new(ip, port)).collect();
    }
    found
}

#[cfg(target_os = "linux")]
mod linux {
    use std::net::IpAddr;
    use std::process::Command;

    use brush_core::sys::accounts;

    /// Asks the system's `getent` for a host, if the system has more sources than the C library. @param host: its name.
    pub(super) fn ask(host: &str) -> Vec<IpAddr> {
        if host.starts_with('-') || accounts::sources("hosts").iter().all(|source| matches!(source.as_str(), "files" | "dns")) {
            return Vec::new();
        }
        let output = crate::orphans::output(Command::new("getent").args(["ahosts", host]));
        output.map(|output| listed(&String::from_utf8_lossy(&output.stdout))).unwrap_or_default()
    }

    /// The addresses in what `getent ahosts` wrote, each once: it has a line for each kind of socket. @param text: what it wrote.
    fn listed(text: &str) -> Vec<IpAddr> {
        let mut found = Vec::new();
        for ip in text.lines().filter_map(|line| line.split_whitespace().next()?.parse().ok()) {
            if !found.contains(&ip) {
                found.push(ip);
            }
        }
        found
    }

    #[cfg(test)]
    mod tests {
        use super::listed;

        #[test]
        fn each_address_is_taken_once() {
            let text = "::1             STREAM printer.local\n::1             DGRAM  \n192.168.1.9     STREAM \n192.168.1.9     RAW    \n";
            assert_eq!(listed(text), ["::1".parse::<std::net::IpAddr>().unwrap(), "192.168.1.9".parse().unwrap()]);
            assert!(listed("").is_empty());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::addresses;

    #[test]
    fn an_address_needs_no_look_up() {
        assert_eq!(addresses("[::1]", 80), ["[::1]:80".parse().unwrap()]);
        assert_eq!(addresses("127.0.0.1", 8080), ["127.0.0.1:8080".parse().unwrap()]);
    }

    #[test]
    fn this_machine_is_known_and_nonsense_is_not() {
        assert!(addresses("localhost", 80).iter().all(|a| a.ip().is_loopback() && a.port() == 80));
        assert!(!addresses("localhost", 80).is_empty());
        assert!(addresses("no such host.invalid", 80).is_empty());
    }
}
