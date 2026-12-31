//! HTTP clients, and which of them may go through a proxy.
//!
//! reqwest follows `HTTP_PROXY` for any address the environment does not
//! exempt, this machine's own included. A dev server and a stand on this
//! machine are plain HTTP, so the proxy was handed the whole request: cookies,
//! tokens, bodies - and could not reach `localhost` of somebody else's machine
//! anyway, so the page did not open either.

/// Whether `address` leads to this machine.
///
/// `localhost` and the names under it are this machine by definition
/// (RFC 6761, 6.3); `0.0.0.0` is what a dev server says it listens on, and
/// connects here.
pub fn on_this_machine(address: &str) -> bool {
    let Some(host) = reqwest::Url::parse(address).ok().and_then(|url| url.host_str().map(str::to_ascii_lowercase)) else {
        return false;
    };
    // An IPv6 host comes in brackets.
    let ip = host.trim_start_matches('[').trim_end_matches(']').parse::<std::net::IpAddr>();
    let named = host.strip_suffix("localhost").is_some_and(|under| under.is_empty() || under.ends_with('.'));
    named || ip.is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
}

/// The start of a client for `address`: no proxy is asked to pass on what is
/// said to this machine, and elsewhere the environment has its say.
pub fn client_to(address: &str) -> reqwest::ClientBuilder {
    let client = reqwest::Client::builder();
    if on_this_machine(address) { client.no_proxy() } else { client }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_machine_is_known_by_all_its_names() {
        for here in [
            "http://localhost:5173",
            "http://LOCALHOST",
            "https://myapp.localhost/",
            "http://127.0.0.1:9",
            "http://127.8.8.8",
            "http://0.0.0.0:3000",
            "http://[::1]:8080",
        ] {
            assert!(on_this_machine(here), "{here}");
        }
        for elsewhere in [
            "http://notlocalhost",
            "http://localhost.example.com",
            "http://192.0.2.1",
            "http://staging:8080",
            "not an address",
        ] {
            assert!(!on_this_machine(elsewhere), "{elsewhere}");
        }
    }
}
