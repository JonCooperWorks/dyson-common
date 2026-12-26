//! OCI image reference and registry authority validation shared across
//! container-service runners.

/// Canonicalized registry server authority and repository path extracted from
/// an OCI image reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedImageRef {
    pub server: String,
    pub repository: String,
}

/// Canonicalize and validate an external container registry server authority
/// (e.g. `ghcr.io`, `https://ghcr.io/`, `index.docker.io` -> `docker.io`,
/// `registry.example.com:5000`). Rejects plaintext `http://`, IP literals
/// (including shorthand/octal/hex numeric forms), `localhost`, single-label
/// hosts, and internal cluster suffixes.
pub fn canonicalize_registry_server(raw: &str) -> Result<String, String> {
    let mut s = raw.trim();
    if s.is_empty() {
        return Err("registry server is required".into());
    }
    if s.len() > 253 {
        return Err("registry server must be at most 253 characters".into());
    }
    if let Some(rest) = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("HTTPS://"))
    {
        s = rest;
    } else if s.contains("://") {
        return Err("registry server must use HTTPS (omit scheme or use https://)".into());
    }
    s = s.trim_end_matches('/');
    if s.is_empty()
        || s.contains('/')
        || s.contains('?')
        || s.contains('#')
        || s.contains('@')
        || s.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(
            "registry server must be a hostname (such as ghcr.io), without paths or credentials"
                .into(),
        );
    }
    if s.contains('[') || s.contains(']') {
        return Err("registry server must be a DNS hostname, not an IP literal".into());
    }

    let lowered = s.to_ascii_lowercase();
    let (host, port) = match lowered.split_once(':') {
        Some((h, p)) => {
            if p.is_empty() || p.contains(':') {
                return Err("invalid registry server port".into());
            }
            let parsed_port: u16 = p
                .parse()
                .map_err(|_| "registry server port must be between 1 and 65535".to_owned())?;
            if parsed_port == 0 {
                return Err("registry server port must be between 1 and 65535".into());
            }
            (h, Some(parsed_port))
        }
        None => (lowered.as_str(), None),
    };

    if host.parse::<std::net::IpAddr>().is_ok() {
        return Err("registry server must be a DNS hostname, not an IP address".into());
    }
    if !is_valid_dns_hostname(host) || !host.contains('.') {
        return Err(format!(
            "registry server {host:?} is not a valid domain name"
        ));
    }
    let tld = host.rsplit('.').next().unwrap_or("");
    // Every public DNS TLD starts with an ASCII letter and has at least two
    // characters (including `xn--` punycode TLDs). Rejecting numeric-leading
    // TLDs also blocks shorthand, octal, and hex IPv4 notations such as
    // `127.1`, `0177.0.0.1`, and `0x7f.0x00.0x00.0x01`.
    if tld.len() < 2 || !tld.as_bytes()[0].is_ascii_alphabetic() {
        return Err("registry server must be a DNS hostname, not an IP address".into());
    }
    if matches!(
        tld,
        "localhost" | "local" | "localdomain" | "internal" | "svc" | "arpa"
    ) {
        return Err(format!(
            "registry server {host:?} is not an external registry hostname"
        ));
    }

    if port.is_none()
        && matches!(
            host,
            "docker.io" | "index.docker.io" | "registry-1.docker.io"
        )
    {
        return Ok("docker.io".into());
    }

    Ok(match port {
        Some(443) | None => host.to_owned(),
        Some(p) => format!("{host}:{p}"),
    })
}

fn is_valid_dns_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    host.split('.').all(|label| {
        let bytes = label.as_bytes();
        !bytes.is_empty()
            && bytes.len() <= 63
            && bytes[0].is_ascii_alphanumeric()
            && bytes[bytes.len() - 1].is_ascii_alphanumeric()
            && bytes
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
    })
}

fn is_valid_oci_repo_segment(seg: &str) -> bool {
    let bytes = seg.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 128
        && !seg.contains("..")
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && (bytes[bytes.len() - 1].is_ascii_lowercase() || bytes[bytes.len() - 1].is_ascii_digit())
        && bytes.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(*b, b'-' | b'_' | b'.')
        })
}

fn is_valid_oci_tag(tag: &str) -> bool {
    let bytes = tag.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 128
        && (bytes[0].is_ascii_alphanumeric() || bytes[0] == b'_')
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'_' | b'-' | b'.'))
}

fn is_valid_oci_digest(digest: &str) -> bool {
    let Some((alg, hex_part)) = digest.split_once(':') else {
        return false;
    };
    !alg.is_empty()
        && alg.len() <= 32
        && alg.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'.' | b'_' | b'-')
        })
        && hex_part.len() >= 32
        && hex_part.len() <= 256
        && hex_part.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Parse and validate an OCI container image reference into its canonical
/// `(server, repository)` tuple, stripping `:tag` and `@digest`.
///
/// Rejects IP literals, `localhost`, single-label hosts with ports, internal
/// cluster suffixes (`.svc`, `.local`, `.internal`, `.localdomain`, `.arpa`),
/// URL schemes, embedded credentials, path traversal, and invalid OCI syntax.
pub fn parse_oci_image_ref(raw: &str) -> Result<ParsedImageRef, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        return Err("image reference must be 1 to 256 characters".into());
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '?' | '#' | '\\'))
    {
        return Err("image reference contains invalid characters".into());
    }

    let without_digest = match trimmed.split_once('@') {
        Some((before, digest)) => {
            if before.is_empty() || !is_valid_oci_digest(digest) {
                return Err(format!("invalid image digest in {trimmed:?}"));
            }
            before
        }
        None => trimmed,
    };

    // Strip optional `:tag` from the final `/`-delimited segment only, so an
    // explicit registry `:port` before `/` is preserved.
    let without_tag = match without_digest.rfind('/') {
        Some(slash_idx) => {
            let last_seg = &without_digest[slash_idx + 1..];
            match last_seg.split_once(':') {
                Some((repo_tail, tag)) => {
                    if repo_tail.is_empty() || !is_valid_oci_tag(tag) {
                        return Err(format!("invalid image tag in {trimmed:?}"));
                    }
                    &without_digest[..slash_idx + 1 + repo_tail.len()]
                }
                None => without_digest,
            }
        }
        None => match without_digest.split_once(':') {
            Some((repo_only, tag)) => {
                if repo_only.is_empty() || !is_valid_oci_tag(tag) {
                    return Err(format!("invalid image tag in {trimmed:?}"));
                }
                repo_only
            }
            None => without_digest,
        },
    };

    let (server, repository) = match without_tag.split_once('/') {
        None => ("docker.io".to_owned(), format!("library/{without_tag}")),
        Some((first, rest)) => {
            let looks_like_host = first.contains('.')
                || first.contains(':')
                || first.eq_ignore_ascii_case("localhost");
            if looks_like_host {
                let server = canonicalize_registry_server(first)?;
                (server, rest.to_owned())
            } else {
                ("docker.io".to_owned(), format!("{first}/{rest}"))
            }
        }
    };

    if repository.is_empty()
        || repository.starts_with('/')
        || repository.ends_with('/')
        || !repository.split('/').all(is_valid_oci_repo_segment)
    {
        return Err(format!(
            "invalid lowercase OCI repository path {repository:?} in {trimmed:?}"
        ));
    }

    Ok(ParsedImageRef { server, repository })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalizes_external_registries_and_rejects_internal_or_ip_hosts() {
        assert_eq!(canonicalize_registry_server("ghcr.io").unwrap(), "ghcr.io");
        assert_eq!(
            canonicalize_registry_server("HTTPS://GHCR.IO/").unwrap(),
            "ghcr.io"
        );
        assert_eq!(
            canonicalize_registry_server("index.docker.io").unwrap(),
            "docker.io"
        );
        assert_eq!(
            canonicalize_registry_server("registry-1.docker.io").unwrap(),
            "docker.io"
        );
        assert_eq!(
            canonicalize_registry_server("registry.acme.example:5000").unwrap(),
            "registry.acme.example:5000"
        );
        assert_eq!(
            canonicalize_registry_server("registry.acme.example:443").unwrap(),
            "registry.acme.example"
        );

        for bad in [
            "",
            "http://ghcr.io",
            "localhost",
            "localhost:5000",
            "LOCALHOST",
            "sub.localhost",
            "127.0.0.1",
            "127.1",
            "10.1",
            "0177.0.0.1",
            "0x7f.0.0.1",
            "0x7f.0x00.0x00.0x01",
            "10.42.0.57:8080",
            "169.254.169.254",
            "100.64.0.1:5000",
            "[::1]:5000",
            "[fd00::1]:5000",
            "reg.default.svc",
            "vmsingle.dyson-metrics.svc:8428",
            "vmsingle.dyson-metrics.svc.cluster.local:8428",
            "metadata.google.internal",
            "box.local",
            "box.localdomain",
            "box.home.arpa",
            "ghcr.io.",
            "vmsingle:8428",
            "registry.acme.example:0",
            "user:pass@ghcr.io",
            "ghcr.io/org",
            "singlelabel",
        ] {
            assert!(
                canonicalize_registry_server(bad).is_err(),
                "expected {bad:?} to be rejected"
            );
        }
    }

    #[test]
    fn parses_valid_oci_image_references() {
        assert_eq!(
            parse_oci_image_ref("nginx:1.27").unwrap(),
            ParsedImageRef {
                server: "docker.io".into(),
                repository: "library/nginx".into(),
            }
        );
        assert_eq!(
            parse_oci_image_ref("nginx").unwrap(),
            ParsedImageRef {
                server: "docker.io".into(),
                repository: "library/nginx".into(),
            }
        );
        assert_eq!(
            parse_oci_image_ref("myuser/myapp").unwrap(),
            ParsedImageRef {
                server: "docker.io".into(),
                repository: "myuser/myapp".into(),
            }
        );
        assert_eq!(
            parse_oci_image_ref("ghcr.io/acme/app:v2.1.0-rc1").unwrap(),
            ParsedImageRef {
                server: "ghcr.io".into(),
                repository: "acme/app".into(),
            }
        );
        let digest = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert_eq!(
            parse_oci_image_ref(&format!(
                "registry.acme.example:5000/team/sub/app:1.0@{digest}"
            ))
            .unwrap(),
            ParsedImageRef {
                server: "registry.acme.example:5000".into(),
                repository: "team/sub/app".into(),
            }
        );
        assert_eq!(
            parse_oci_image_ref(&format!("ghcr.io/acme/app@{digest}")).unwrap(),
            ParsedImageRef {
                server: "ghcr.io".into(),
                repository: "acme/app".into(),
            }
        );
    }

    #[test]
    fn rejects_internal_ip_and_malformed_oci_image_references() {
        for bad in [
            "",
            "   ",
            "nginx:1.27 extra",
            "nginx:1.27\nfoo",
            "https://ghcr.io/acme/app:1",
            "http://10.42.0.57:8080/x:1",
            "10.42.0.57:8080/x:1",
            "127.0.0.1/x:1",
            "127.1/x:1",
            "0177.0.0.1/x:1",
            "0x7f.0.0.1/x:1",
            "0x7f.0x00.0x00.0x01/x:1",
            "169.254.169.254/latest:1",
            "100.64.0.5:5000/x:1",
            "[::1]:5000/app:v1",
            "localhost/app:v1",
            "localhost:5000/app:v1",
            "LOCALHOST/app:v1",
            "vmsingle:8428/x:1",
            "vmsingle.dyson-metrics.svc:8428/x:1",
            "vmsingle.dyson-metrics.svc.cluster.local:8428/x:1",
            "metadata.google.internal/x:1",
            "box.local/x:1",
            "box.localdomain/x:1",
            "box.home.arpa/x:1",
            "ghcr.io./acme/app:v1",
            "user:pass@ghcr.io/acme/app:v1",
            "ghcr.io/Acme/UpperCase:v1",
            "ghcr.io/org/../evil:v1",
            "ghcr.io/org/a..b:v1",
            "ghcr.io/org//app:v1",
            "ghcr.io/org/app:",
            "ghcr.io/org/app:-badtag",
            "ghcr.io/org/app:v1:v2",
            "ghcr.io/org/app@sha256:short",
            "ghcr.io/org/app?foo=1",
            "ghcr.io/org/app#frag",
            "ghcr.io/org\\app:v1",
        ] {
            assert!(
                parse_oci_image_ref(bad).is_err(),
                "expected {bad:?} to be rejected"
            );
        }
    }
}
