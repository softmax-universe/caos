//! The `git` a `:@@=` locator fetch runs as.
//!
//! [`import`](crate::import) is the narrow surface a human-driven
//! `import-source` call gets: HTTPS only, because a model chooses that URL. A
//! locator is different — it is written in a `.caos-expr` by whoever wrote the
//! repository, and the grammar has always admitted `git+ssh://`, `git+file://`
//! and `github:` alongside `git+https://` (design/flake-inputs.md). So this
//! keeps `import`'s hardening — a cleared environment, no ambient credential
//! helper, no config injection, no redirects, a timeout — and widens only the
//! protocol whitelist to the schemes the grammar names.
//!
//! **Credentials are the caller's, scoped to one URL.** An HTTPS locator reuses
//! `import`'s helper verbatim, so a token reaches exactly the host and path it
//! was issued for and nothing else. Every other scheme runs with no credential
//! at all: `ssh://` uses whatever key the server's environment gives it, and
//! `file://` needs none.

use std::process::Command;

/// The protocols a locator may name, and the only ones git is allowed to speak.
/// This list IS the documented grammar (README, design/flake-inputs.md); if one
/// grows the other must, and a scheme reaching a `git fetch` without appearing
/// in both is the bug this comment exists to prevent.
///
/// **An unauthenticated transport is not a weaker guarantee here, and that is
/// why `git://` and `http://` are listed.** What protects the content is the
/// PIN, not the connection: an object's name is the hash of its bytes, the
/// locator names a full commit sha, and `index-pack` recomputes every name it
/// receives — so a hostile server cannot substitute content under a pinned rev
/// without a SHA-1 collision, which git's collision-detecting SHA-1 rejects.
/// (Measured: flipping one byte in a source pack fails the fetch with `packed
/// object … is corrupt`.) `server::locator` then re-verifies by resolving the
/// rev and publishes with `index-pack --strict`. What an unauthenticated
/// transport does cost is confidentiality and availability — an observer sees
/// what is fetched, an active attacker can deny it — and neither can change
/// what enters a cache key.
///
/// `http` is not a test affordance: dev mode writes one. `repointAtDev`
/// (integrations/claude-code/cloud/bootstrap.go) rewrites a pin to
/// `git+<--server>`, and `--server` may be an `http://` URL for a server
/// reachable without a ticket.
///
/// `caos` is deliberately ABSENT: a `git+caos://` locator names the caos server
/// itself, so it is answered from that server's own object store rather than
/// fetched (`server::locator`), and there is no `git-remote-caos` here to speak
/// it with.
const PROTOCOLS: &[&str] = &["https", "http", "git", "ssh", "file"];

/// Build the `git` a locator fetch runs as, for `url` (already a git-speakable
/// URL — `GitRef::fetch_url` has undone the `git+`/`github:` sugar).
pub fn fetch_command(url: &str, token: Option<&str>) -> Result<Command, String> {
    if url.starts_with("https://") {
        return crate::import::git(url, token);
    }
    let scheme = url
        .split_once("://")
        .map(|(scheme, _)| scheme)
        .ok_or_else(|| format!("locator url {url:?} names no protocol"))?;
    if !PROTOCOLS.contains(&scheme) {
        return Err(format!(
            "locator url {url:?} uses {scheme:?}, which this server will not fetch \
             (allowed: {})",
            PROTOCOLS.join(", ")
        ));
    }
    if url.bytes().any(|c| c <= b' ' || c >= 127) {
        return Err(format!(
            "locator url {url:?} has a control or non-ASCII byte"
        ));
    }
    if token.is_some() {
        return Err(format!(
            "a Git token is only carried over https://, not {scheme}://"
        ));
    }
    let mut cmd = Command::new("timeout");
    cmd.args(["--kill-after=5", "300", "git"]);
    cmd.env_clear();
    for name in ["PATH", "SSL_CERT_FILE", "GIT_SSL_CAINFO", "HOME"] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", scheme)
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args([
            "-c",
            "credential.helper=",
            "-c",
            "http.followRedirects=false",
            "-c",
            "http.extraHeader=",
            "-c",
            "fetch.writeCommitGraph=false",
        ]);
    cmd.stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    Ok(cmd)
}

/// Which locators a caos SERVER may fetch, as opposed to a client.
///
/// The grammar's whole scheme list is right for a client: whatever it reaches,
/// it reaches with its own network and its own keys. A server fetching a
/// `:@@=` is fetching on behalf of whoever wrote the expression, from inside
/// the server's network and as the server's user, so the full list there is an
/// SSRF primitive: `git+file:///data/caos/stack/secrets.git` reads the host's
/// disk, `git+ssh://` authenticates with the server's `~/.ssh`, and
/// `git+http://169.254.169.254/…` reaches the cloud metadata service.
///
/// [`Strict`](ServerPolicy::Strict) — the default — therefore fetches
/// `https://` only, and only from a host whose every address is public; the
/// address checked is the address dialed (`http.curloptResolve` pins it), so a
/// name cannot re-resolve somewhere private between the check and the fetch.
/// [`Open`](ServerPolicy::Open) is the grammar's full list, for dev and test
/// stacks whose fixtures serve `git://` and `http://` from a stub on a private
/// address. A `git+caos://` locator is this server and never fetched, so
/// neither policy concerns it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerPolicy {
    Strict,
    Open,
}

impl ServerPolicy {
    /// The environment variable a server reads its policy from.
    pub const ENV: &'static str = "CAOS_LOCATOR_POLICY";

    /// Unset or empty is [`Strict`](ServerPolicy::Strict); anything other than
    /// `strict` or `open` is an error rather than a guess, so a typo cannot
    /// quietly open a production server.
    pub fn from_env() -> Result<Self, String> {
        Self::parse(std::env::var(Self::ENV).ok().as_deref())
    }

    pub fn parse(value: Option<&str>) -> Result<Self, String> {
        match value.unwrap_or("") {
            "" | "strict" => Ok(Self::Strict),
            "open" => Ok(Self::Open),
            other => Err(format!(
                "{}={other:?}: expected `strict` or `open`",
                Self::ENV
            )),
        }
    }
}

/// [`fetch_command`], restricted by a server's [`ServerPolicy`].
pub fn server_fetch_command(
    url: &str,
    token: Option<&str>,
    policy: ServerPolicy,
) -> Result<Command, String> {
    if policy == ServerPolicy::Open {
        return fetch_command(url, token);
    }
    let (host, _) = crate::import::remote(url).map_err(|_| {
        format!(
            "this server fetches locators over https:// only, from a public host \
             ({} is `strict`), and {url:?} is not one",
            ServerPolicy::ENV
        )
    })?;
    let (name, port) = match host.split_once(':') {
        Some((name, port)) => (
            name,
            port.parse::<u16>()
                .map_err(|_| format!("locator url {url:?} has a bad port"))?,
        ),
        None => (host, 443),
    };
    let address = public_address(name, port)?;
    let pinned = match address {
        std::net::IpAddr::V4(v4) => format!("{name}:{port}:{v4}"),
        std::net::IpAddr::V6(v6) => format!("{name}:{port}:[{v6}]"),
    };
    let mut command = crate::import::git(url, token)?;
    command.args(["-c", &format!("http.curloptResolve={pinned}")]);
    Ok(command)
}

/// The address to dial for `name`, if EVERY address it resolves to is public.
/// All of them, not the first: curl may try any, and a name that answers one
/// public and one private address is exactly what a rebinding attack serves.
fn public_address(name: &str, port: u16) -> Result<std::net::IpAddr, String> {
    use std::net::ToSocketAddrs;
    let addresses: Vec<std::net::IpAddr> = (name, port)
        .to_socket_addrs()
        .map_err(|e| format!("cannot resolve locator host {name:?}: {e}"))?
        .map(|a| a.ip())
        .collect();
    let first = *addresses
        .first()
        .ok_or_else(|| format!("locator host {name:?} resolves to nothing"))?;
    if let Some(private) = addresses.iter().find(|a| !is_public(**a)) {
        return Err(format!(
            "locator host {name:?} resolves to {private}, which is not a public \
             address; this server does not fetch from its own network ({} is `strict`)",
            ServerPolicy::ENV
        ));
    }
    Ok(first)
}

/// Whether `address` is on the public internet: not loopback, private,
/// link-local (the metadata service), shared/CGNAT, documentation, benchmark,
/// multicast or reserved, and not an IPv6 form wrapping one of those.
pub fn is_public(address: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match address {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(a == 0
                || a == 10
                || a == 127
                || (a == 100 && (64..128).contains(&b))
                || (a == 169 && b == 254)
                || (a == 172 && (16..32).contains(&b))
                || (a == 192 && b == 168)
                || (a == 192 && b == 0 && (c == 0 || c == 2))
                || (a == 198 && (b == 18 || b == 19))
                || (a == 198 && b == 51 && c == 100)
                || (a == 203 && b == 0 && c == 113)
                || a >= 224)
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public(IpAddr::V4(v4));
            }
            let s = v6.segments();
            // NAT64 (64:ff9b::/96) carries an IPv4 address in its low bits.
            if s[0] == 0x64 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0] {
                let o = v6.octets();
                return is_public(IpAddr::V4(std::net::Ipv4Addr::new(
                    o[12], o[13], o[14], o[15],
                )));
            }
            !(v6.is_unspecified()
                || v6.is_loopback()
                || (s[0] & 0xfe00) == 0xfc00 // unique local
                || (s[0] & 0xffc0) == 0xfe80 // link-local
                || (s[0] & 0xff00) == 0xff00 // multicast
                || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
                || s[..6] == [0, 0, 0, 0, 0, 0]) // IPv4-compatible, deprecated
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_is_the_default_and_a_typo_is_refused() {
        assert_eq!(ServerPolicy::parse(None).unwrap(), ServerPolicy::Strict);
        assert_eq!(ServerPolicy::parse(Some("")).unwrap(), ServerPolicy::Strict);
        assert_eq!(
            ServerPolicy::parse(Some("strict")).unwrap(),
            ServerPolicy::Strict
        );
        assert_eq!(
            ServerPolicy::parse(Some("open")).unwrap(),
            ServerPolicy::Open
        );
        assert!(ServerPolicy::parse(Some("Open")).is_err());
        assert!(ServerPolicy::parse(Some("yes")).is_err());
    }

    #[test]
    fn a_strict_server_fetches_public_https_only() {
        let strict = ServerPolicy::Strict;
        // A literal public address needs no DNS, so this is deterministic.
        assert!(server_fetch_command("https://1.1.1.1/o/r", None, strict).is_ok());
        for url in [
            "http://1.1.1.1/o/r",
            "git://1.1.1.1/o/r",
            "ssh://git@1.1.1.1/o/r",
            "file:///data/caos/stack/secrets.git",
            "file:///etc",
            "https://127.0.0.1/o/r",
            "https://127.0.0.1:8080/o/r",
            "https://10.0.0.2/o/r",
            "https://172.16.0.1/o/r",
            "https://192.168.1.1/o/r",
            "https://169.254.169.254/latest/meta-data",
            "https://100.64.0.1/o/r",
            "https://0.0.0.0/o/r",
            "https://localhost/o/r",
            "https://user@1.1.1.1/o/r",
            "--upload-pack=touch /tmp/pwned",
            "-uhttps://1.1.1.1/o/r",
            "ext::sh -c id",
        ] {
            assert!(
                server_fetch_command(url, None, strict).is_err(),
                "{url} was allowed under the strict policy"
            );
        }
    }

    #[test]
    fn the_strict_command_dials_the_address_it_checked() {
        let command =
            server_fetch_command("https://1.1.1.1/o/r", None, ServerPolicy::Strict).unwrap();
        let args: Vec<_> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(
            args.contains(&"http.curloptResolve=1.1.1.1:443:1.1.1.1".to_string()),
            "{args:?}"
        );
        let protocol = command
            .get_envs()
            .find(|(k, _)| *k == "GIT_ALLOW_PROTOCOL")
            .and_then(|(_, v)| v)
            .unwrap();
        assert_eq!(protocol, "https");
    }

    #[test]
    fn an_open_server_keeps_the_grammar_s_schemes() {
        for url in ["git://10.0.0.2/r", "http://127.0.0.1/r", "file:///srv/r"] {
            assert!(server_fetch_command(url, None, ServerPolicy::Open).is_ok());
        }
        assert!(server_fetch_command("ext::sh -c id", None, ServerPolicy::Open).is_err());
    }

    #[test]
    fn private_and_reserved_addresses_are_not_public() {
        for address in [
            "0.0.0.0",
            "10.1.2.3",
            "127.0.0.1",
            "100.100.100.100",
            "169.254.169.254",
            "172.31.255.255",
            "192.168.0.1",
            "192.0.2.1",
            "198.18.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fd00::1",
            "fe80::1",
            "ff02::1",
            "2001:db8::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "64:ff9b::a9fe:a9fe",
            "::127.0.0.1",
        ] {
            assert!(!is_public(address.parse().unwrap()), "{address}");
        }
        for address in ["1.1.1.1", "140.82.112.3", "172.32.0.1", "2606:4700::1111"] {
            assert!(is_public(address.parse().unwrap()), "{address}");
        }
    }

    #[test]
    fn the_grammar_s_schemes_are_the_fetchable_ones() {
        for url in [
            "https://github.com/o/r",
            "http://10.0.0.2:9418/r",
            "git://10.0.0.2/r",
            "ssh://git@github.com/o/r",
            "file:///srv/r",
        ] {
            assert!(fetch_command(url, None).is_ok(), "{url}");
        }
        // `caos://` is this server; nothing fetches it. `ext::` is a command.
        for url in ["caos://ticket/r", "ext::sh -c id", "/tmp/r", "o/r"] {
            assert!(fetch_command(url, None).is_err(), "{url}");
        }
    }

    /// EVERY fetchable scheme still has to pin a commit — the property the
    /// grammar exists for, checked against the whitelist itself rather than a
    /// list written out by hand, so adding a protocol cannot quietly add one
    /// that takes a branch name.
    #[test]
    fn every_fetchable_scheme_must_pin_a_commit() {
        for scheme in PROTOCOLS {
            let base = format!("git+{scheme}://host/repo");
            assert!(
                crate::parse_git_ref(&base)
                    .unwrap_err()
                    .contains("must pin a commit"),
                "{base} was accepted without a rev"
            );
            assert!(
                crate::parse_git_ref(&format!("{base}?ref=main"))
                    .unwrap_err()
                    .contains("mutable"),
                "{base} accepted a branch name"
            );
            assert!(
                crate::parse_git_ref(&format!("{base}?rev=abc123"))
                    .unwrap_err()
                    .contains("full-length"),
                "{base} accepted a short rev"
            );
            let pinned = format!("{base}?rev={}", "0".repeat(40));
            assert!(crate::parse_git_ref(&pinned).is_ok(), "{pinned}");
        }
    }

    /// The whitelist and the scheme list the PARSER suggests are two statements
    /// of one rule (design/flake-inputs.md). A protocol reachable by `git fetch`
    /// but absent from the error text is a format that grew without being
    /// written down, which is how the two drift.
    #[test]
    fn the_documented_schemes_are_the_fetchable_ones() {
        let message = crate::parse_git_ref("nope://host/r").unwrap_err();
        for scheme in PROTOCOLS {
            assert!(
                message.contains(&format!("git+{scheme}://")),
                "{scheme} is fetchable but the grammar's error text omits it: {message}"
            );
        }
    }

    #[test]
    fn a_token_rides_only_on_https() {
        assert!(fetch_command("https://h/r", Some("t")).is_ok());
        assert!(fetch_command("ssh://h/r", Some("t"))
            .unwrap_err()
            .contains("only carried over https"));
    }
}
