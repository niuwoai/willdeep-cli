//! A closed set of read-only delivery assertions. The CLI and configured
//! verification gate accept exactly the same grammar. No free-form commands,
//! URLs, credentials, local paths, abbreviated object IDs or flag passthrough.

#[derive(Debug, PartialEq, Eq)]
pub enum DeliveryCheck<'a> {
    Commit(&'a str),
    Push {
        branch: &'a str,
        sha: &'a str,
    },
    Pull {
        repo: &'a str,
        number: u64,
        head: &'a str,
        merged: bool,
    },
    Release {
        repo: &'a str,
        tag: &'a str,
        asset: &'a str,
    },
    Download {
        repo: &'a str,
        tag: &'a str,
        asset: &'a str,
        sha256: &'a str,
    },
    Installed(&'a str),
}

fn name(s: &str) -> bool {
    (1..=160).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && !s.ends_with('.')
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
}
fn repository(s: &str) -> bool {
    s.split_once('/')
        .is_some_and(|(owner, repo)| name(owner) && name(repo))
}
fn hash(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl<'a> DeliveryCheck<'a> {
    pub fn parse(args: &'a [String]) -> Option<Self> {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        match args.as_slice() {
            ["commit", sha] if hash(sha, 40) => Some(Self::Commit(sha)),
            ["push", branch, sha]
                if hash(sha, 40)
                    && branch.len() <= 240
                    && branch.split('/').all(|s| name(s) && !s.ends_with(".lock")) =>
            {
                Some(Self::Push { branch, sha })
            }
            [op @ ("pr" | "merge"), repo, number, head]
                if repository(repo)
                    && hash(head, 40)
                    && number.bytes().all(|b| b.is_ascii_digit()) =>
            {
                let number = number.parse::<u64>().ok()?;
                (number > 0).then_some(Self::Pull {
                    repo,
                    number,
                    head,
                    merged: *op == "merge",
                })
            }
            ["release", repo, tag, asset] if repository(repo) && name(tag) && name(asset) => {
                Some(Self::Release { repo, tag, asset })
            }
            ["download", repo, tag, asset, sha256]
                if repository(repo) && name(tag) && name(asset) && hash(sha256, 64) =>
            {
                Some(Self::Download {
                    repo,
                    tag,
                    asset,
                    sha256,
                })
            }
            ["installed", version] if name(version) && version.as_bytes()[0].is_ascii_digit() => {
                Some(Self::Installed(version))
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn delivery_checks_are_literal_and_scoped() {
        let sha = "a".repeat(40);
        let valid = |s: &str| {
            DeliveryCheck::parse(&s.split_whitespace().map(String::from).collect::<Vec<_>>())
                .is_some()
        };
        for cmd in [
            format!("commit {sha}"),
            format!("push feat/sync {sha}"),
            format!("pr org/project 3 {sha}"),
            format!("merge org/project 3 {sha}"),
            "release org/project v1.0 app.zip".into(),
            format!("download org/project v1.0 app.zip {}", "c".repeat(64)),
            "installed 1.0".into(),
        ] {
            assert!(valid(&cmd), "{cmd}");
        }
        for cmd in [
            format!("push --upload-pack=bad {sha}"),
            format!("push a/../b {sha}"),
            format!("pr org/project 0 {sha}"),
            format!("merge org/project 3 {sha} --help"),
            "release org/project v1 *".into(),
            "release org/project/extra v1 a.zip".into(),
            "download org/project v1 a.zip short".into(),
            "commit HEAD".into(),
            "installed --help".into(),
        ] {
            assert!(!valid(&cmd), "{cmd}");
        }
    }
}
