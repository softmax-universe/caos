//! Operator authorization for image-declared privileges. Never read policy from a job.
use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Default)]
pub(crate) struct GrantPolicy(Vec<(String, Vec<String>)>);

fn digest(s: &str) -> bool {
    s.strip_prefix("sha256:").is_some_and(|h| {
        h.len() == 64
            && h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn repository(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with(['/', ':', '-'])
        && !s.ends_with(['/', ':'])
        && !s.contains("..")
        && !s.rsplit('/').next().unwrap_or("").contains(':')
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"/._-:".contains(&b))
}

impl GrantPolicy {
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let mut rules = Vec::new();
        for (i, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let fields: Vec<_> = line.split_whitespace().collect();
            let bad = || format!("invalid grant policy line {}: {line:?}", i + 1);
            if fields.len() != 2 {
                return Err(bad());
            }
            let matcher = fields[0];
            if matcher != "*"
                && !digest(matcher)
                && (matcher.starts_with("sha256:")
                    || !repository(matcher.strip_suffix("/*").unwrap_or(matcher)))
            {
                return Err(bad());
            }
            let grants: Vec<_> = fields[1].split(',').map(str::to_string).collect();
            for grant in &grants {
                if !matches!(grant.as_str(), "socket" | "sys_admin" | "volumes")
                    && !grant.strip_prefix("device:").is_some_and(|p| {
                        p.starts_with("/dev/")
                            && super::valid_mountpoint(p)
                            && !p.contains(['*', '?', '[', ']', '\\'])
                            && !p.contains("//")
                            && !p.ends_with('/')
                            && !p.split('/').any(|part| part == ".")
                    })
                {
                    return Err(bad());
                }
            }
            rules.push((matcher.to_string(), grants));
        }
        Ok(Self(rules))
    }

    pub(crate) fn from_env() -> Result<Self, String> {
        let mut text = std::env::var("CAOS_RUNNER_GRANT_POLICY")
            .map_err(|e| e.to_string())
            .or_else(|e| match std::env::var_os("CAOS_RUNNER_GRANT_POLICY") {
                None => Ok(String::new()),
                Some(_) => Err(e),
            })?;
        if let Some(path) = std::env::var_os("CAOS_RUNNER_GRANT_POLICY_FILE") {
            text.push('\n');
            text.push_str(
                &std::fs::read_to_string(&path)
                    .map_err(|e| format!("reading CAOS_RUNNER_GRANT_POLICY_FILE {path:?}: {e}"))?,
            );
        }
        Self::parse(&text)
    }

    pub(crate) fn allows(&self, image: &InspectedImage, grant: &str) -> bool {
        self.0.iter().any(|(matcher, grants)| {
            grants.iter().any(|g| g == grant)
                && (matcher == "*"
                    || (digest(matcher)
                        && (image.id == *matcher
                            || image
                                .repo_digests
                                .iter()
                                .any(|r| r.rsplit_once('@').is_some_and(|(_, d)| d == matcher))))
                    || (!digest(matcher)
                        && image.repo_digests.iter().any(|r| {
                            r.rsplit_once('@').is_some_and(|(repo, _)| {
                                if let Some(prefix) = matcher.strip_suffix('*') {
                                    repo.starts_with(prefix)
                                } else {
                                    repo == matcher
                                }
                            })
                        })))
        })
    }
}

#[derive(Clone)]
pub(crate) struct InspectedImage {
    pub(crate) id: String,
    pub(crate) repo_digests: Vec<String>,
    pub(crate) config: ImageConfig,
}

#[derive(Clone)]
pub(crate) struct ImageConfig {
    pub(crate) env: Option<Vec<String>>,
}

/// Failed pulls/inspects are retryable, not permanent negative cache entries.
pub(crate) fn memoized_inspect(
    memo: &Mutex<HashMap<String, InspectedImage>>,
    image_ref: &str,
    inspect: impl FnOnce() -> Result<InspectedImage, String>,
) -> Result<InspectedImage, String> {
    if let Some(image) = memo.lock().expect("grant memo").get(image_ref) {
        return Ok(image.clone());
    }
    let image = inspect()?;
    memo.lock()
        .expect("grant memo")
        .insert(image_ref.to_string(), image.clone());
    Ok(image)
}

impl InspectedImage {
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, String> {
        let v: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        let id = v["Id"]
            .as_str()
            .filter(|s| digest(s))
            .ok_or("inspect missing valid Id")?
            .to_string();
        let strings = |v: &serde_json::Value| -> Result<Vec<String>, String> {
            if v.is_null() {
                return Ok(Vec::new());
            }
            v.as_array()
                .ok_or_else(|| "inspect expected string array".to_string())?
                .iter()
                .map(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .ok_or_else(|| "inspect expected string".to_string())
                })
                .collect()
        };
        if !v["Config"].is_object() {
            return Err("inspect missing Config".into());
        }
        Ok(Self {
            id,
            repo_digests: strings(&v["RepoDigests"])?,
            config: ImageConfig {
                env: Some(strings(&v["Config"]["Env"])?),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn image() -> InspectedImage {
        InspectedImage {
            id: format!("sha256:{}", "a".repeat(64)),
            repo_digests: vec![format!(
                "registry:5000/team/image@sha256:{}",
                "b".repeat(64)
            )],
            config: ImageConfig { env: None },
        }
    }
    #[test]
    fn policy_parsing() {
        for valid in [
            "",
            "# comment\n",
            "* socket,sys_admin,device:/dev/fuse,volumes",
            "registry:5000/team/* socket",
            "registry:5000/team/image volumes",
        ] {
            assert!(GrantPolicy::parse(valid).is_ok(), "{valid}");
        }
        for invalid in [
            "*",
            "* socket extra",
            "* unknown",
            "* socket,",
            "sha256:bad socket",
            "repo* socket",
            "* device:*",
            "* device:/dev/*",
            "* device:/dev/../sda",
            "* device:/etc/passwd",
            "* device:/dev/./fuse",
            "* device:/dev//fuse",
        ] {
            assert!(GrantPolicy::parse(invalid).is_err(), "{invalid}");
        }
    }
    #[test]
    fn matches_identity_not_env_or_similar_repository() {
        let image = image();
        for matcher in [
            image.id.clone(),
            format!("sha256:{}", "b".repeat(64)),
            "registry:5000/team/image".into(),
            "registry:5000/team/*".into(),
            "*".into(),
        ] {
            let p = GrantPolicy::parse(&format!("{matcher} socket,device:/dev/fuse")).unwrap();
            assert!(p.allows(&image, "socket"));
            assert!(p.allows(&image, "device:/dev/fuse"));
            assert!(!p.allows(&image, "device:/dev/sda"));
            assert!(!p.allows(&image, "sys_admin"));
        }
        for matcher in [
            "registry:5000/team/imag",
            "registry:5000/tea/*",
            "registry:5000/team/image-evil",
        ] {
            assert!(!GrantPolicy::parse(&format!("{matcher} socket"))
                .unwrap()
                .allows(&image, "socket"));
        }
        assert!(!GrantPolicy::default().allows(&image, "socket"));
    }
    #[test]
    fn inspect_metadata_validation() {
        for invalid in [
            b"not json".as_slice(),
            b"{}",
            br#"{"Id":"sha256:bad","Config":{}}"#,
        ] {
            assert!(InspectedImage::parse(invalid).is_err());
        }
        let image = image();
        // A manifest digest in Config.Env is not an inspected identity.
        let mut spoofed = image.clone();
        spoofed.config.env = Some(vec![format!("Id=sha256:{}", "c".repeat(64))]);
        assert!(
            !GrantPolicy::parse(&format!("sha256:{} socket", "c".repeat(64)))
                .unwrap()
                .allows(&spoofed, "socket")
        );
        assert!(
            !GrantPolicy::parse(&format!("sha256:{} socket", "d".repeat(64)))
                .unwrap()
                .allows(&image, "socket")
        );
    }

    #[test]
    fn failed_inspect_is_not_memoized() {
        let memo = Mutex::new(HashMap::new());
        assert!(memoized_inspect(&memo, "ref", || Err("transient".into())).is_err());
        assert!(memo.lock().unwrap().is_empty());
        assert!(memoized_inspect(&memo, "ref", || Ok(image())).is_ok());
        assert!(
            memoized_inspect(&memo, "ref", || panic!("successful inspect must be cached")).is_ok()
        );
    }
}
