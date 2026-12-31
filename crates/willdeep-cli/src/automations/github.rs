//! Host-only GitHub operations. Only the delivery controller decides which actions
//! are authorized. Inputs from GitHub and workers never select verbs or commands.
use std::{path::Path, process::Stdio, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

mod delivery;
pub(crate) use delivery::{
    checks, comment_issue, confirm_merge, find_pr, get_remote_head, merge, merge_ready, publish,
    push,
};
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Binding {
    pub host: String,
    pub repo: String,
    pub repo_id: u64,
    pub login: String,
    pub remote: String,
    pub branch: String,
    pub default_branch: String,
    pub base_sha: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Issue {
    pub number: u64,
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub last_comment_url: Option<String>,
    pub updated_at: String,
    pub url: String,
    pub fingerprint: String,
    pub open: bool,
    pub labels: Vec<String>,
    #[serde(default)]
    pub member: bool,
    pub linked_prs: Vec<u64>,
    pub blocked: bool,
}

impl Issue {
    /// The existing PR is only exempt after its branch and SHA are reconciled.
    pub(crate) fn blocked_except(&self, owned: Option<u64>) -> bool {
        !self.open
            || self.labels.iter().any(|s| s.eq_ignore_ascii_case("claude"))
            || self.linked_prs.iter().any(|&n| Some(n) != owned)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Page {
    pub issues: Vec<Issue>,
    pub next_page: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct PullRequest {
    pub number: u64,
    pub url: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) enum Checks {
    Passed,
    Pending,
    Failed(String),
    Missing,
}

pub(super) const READ_INTERRUPTED: &str = "GitHub read interrupted by a transport error";
pub(super) const GH_FAILED: &str =
    "GitHub request failed; check credentials, rate limits and remote state";

// Match only GETs and our fixed read-only GraphQL query. No remote write is
// safe to replay based on an error string, even if its response was lost.
fn transport_failure(args: &[&str], input: Option<&[u8]>, stderr: &[u8]) -> bool {
    let read = match args {
        ["api", "--hostname", _, "--method", "GET", _] => true,
        [
            "api",
            "--hostname",
            _,
            "--method",
            "POST",
            "graphql",
            "--input",
            "-",
        ] => input
            .and_then(|data| serde_json::from_slice::<Value>(data).ok())
            .is_some_and(|v| v["query"].as_str().is_some_and(|q| q.starts_with("query("))),
        _ => false,
    };
    let message = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    read && !message.contains("http 4")
        && [
            ": eof",
            "unexpected eof",
            "tls handshake timeout",
            "i/o timeout",
            "connection reset by peer",
            "network is unreachable",
            "temporary failure in name resolution",
        ]
        .iter()
        .any(|marker| message.contains(marker))
}

const READ_BACKOFF: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(3)];

async fn retry_reads<T, F: Future<Output = Result<Option<T>>>>(
    mut attempt: impl FnMut() -> F,
    delays: &[Duration],
) -> Result<T> {
    let mut delays = delays.iter();
    loop {
        if let Some(value) = attempt().await? {
            return Ok(value);
        }
        let delay = delays.next().context(READ_INTERRUPTED)?;
        tokio::time::sleep(*delay).await;
    }
}

async fn command(
    root: &Path,
    bin: &str,
    args: &[&str],
    input: Option<&[u8]>,
    limit: u64,
) -> Result<Vec<u8>> {
    tokio::time::timeout(
        Duration::from_secs(60),
        retry_reads(
            || command_once(root, bin, args, input, limit),
            &READ_BACKOFF,
        ),
    )
    .await
    .context("Remote operation timed out; reconcile before retrying")?
}

// Only classified read failures return None. Never persist stderr, API error
// bodies, credential-bearing URLs, or raw argv.
async fn command_once(
    root: &Path,
    bin: &str,
    args: &[&str],
    input: Option<&[u8]>,
    limit: u64,
) -> Result<Option<Vec<u8>>> {
    let mut cmd = Command::new(resolve_program(bin)?);
    cmd.args(args)
        .current_dir(root)
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_PAGER", "cat")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(if bin == "gh" {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().with_context(|| launch_error(bin))?;
    if let Some(input) = input {
        child
            .stdin
            .take()
            .context("Missing input stream")?
            .write_all(input)
            .await?;
    }
    let mut bytes = Vec::new();
    let mut errors = Vec::new();
    let mut stdout = child
        .stdout
        .take()
        .context("Missing output stream")?
        .take(limit + 1);
    let stderr = child.stderr.take();
    tokio::try_join!(
        async {
            stdout.read_to_end(&mut bytes).await?;
            ensure!(
                bytes.len() as u64 <= limit,
                "{bin} response exceeded size budget"
            );
            Ok::<_, anyhow::Error>(())
        },
        async {
            if let Some(mut stream) = stderr {
                (&mut stream).take(4096).read_to_end(&mut errors).await?;
                tokio::io::copy(&mut stream, &mut tokio::io::sink()).await?;
            }
            Ok::<_, anyhow::Error>(())
        }
    )?;
    if !child.wait().await?.success() {
        if bin == "gh" && transport_failure(args, input, &errors) {
            return Ok(None);
        }
        if bin == "gh" {
            bail!(GH_FAILED);
        }
        bail!("{bin} failed; check credentials, rate limits and remote state");
    }
    Ok(Some(bytes))
}

pub(super) const GH_MISSING: &str = "GitHub CLI executable not found";
pub(super) const GIT_MISSING: &str = "Git executable not found";
pub(super) const GH_LAUNCH: &str = "Cannot launch gh";
pub(super) const GIT_LAUNCH: &str = "Cannot launch git";

fn launch_error(bin: &str) -> &'static str {
    if bin == "gh" { GH_LAUNCH } else { GIT_LAUNCH }
}

// A shared daemon can predate the desktop adapter. Never search relative
// entries against the repository, or fall back after a failed remote write.
#[cfg(unix)]
fn executable(
    bin: &str,
    dirs: impl Iterator<Item = std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    dirs.filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(bin))
        .find(|path| {
            path.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

#[cfg(unix)]
fn resolve_program(bin: &str) -> Result<std::path::PathBuf> {
    resolve_in_path(bin, &std::env::var_os("PATH").unwrap_or_default())
}

#[cfg(unix)]
fn resolve_in_path(bin: &str, path: &std::ffi::OsStr) -> Result<std::path::PathBuf> {
    #[cfg(target_os = "macos")]
    let extra = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"];
    #[cfg(not(target_os = "macos"))]
    let extra: [&str; 0] = [];
    executable(
        bin,
        std::env::split_paths(path).chain(extra.into_iter().map(Into::into)),
    )
    .context(if bin == "gh" { GH_MISSING } else { GIT_MISSING })
}

#[cfg(not(unix))]
fn resolve_program(bin: &str) -> Result<std::path::PathBuf> {
    Ok(bin.into())
}

pub(super) async fn tool_available(root: &Path, bin: &str) -> bool {
    matches!(
        tokio::time::timeout(
            Duration::from_secs(4),
            command(root, bin, &["--version"], None, 4096)
        )
        .await,
        Ok(Ok(_))
    )
}

pub(super) async fn login_status(root: &Path, binding: Option<&Binding>) -> &'static str {
    let host = binding.map_or("github.com", |b| b.host.as_str());
    match tokio::time::timeout(Duration::from_secs(10), api(root, host, "user", None)).await {
        Ok(Ok(user)) if user["login"].is_string() => {
            if binding.is_some_and(|b| user["login"] != b.login) {
                "mismatch"
            } else {
                "ok"
            }
        }
        _ => "unverified",
    }
}

async fn git(root: &Path, args: &[&str]) -> Result<String> {
    Ok(
        String::from_utf8(command(root, "git", args, None, 64 * 1024).await?)?
            .trim_end()
            .to_owned(),
    )
}

async fn api(root: &Path, host: &str, endpoint: &str, payload: Option<Value>) -> Result<Value> {
    let mut args = vec!["api", "--hostname", host, "--method"];
    let input = if let Some(body) = payload {
        args.extend(["POST", endpoint, "--input", "-"]);
        Some(serde_json::to_vec(&body)?)
    } else {
        args.extend(["GET", endpoint]);
        None
    };
    let bytes = command(root, "gh", &args, input.as_deref(), 12 * 1024 * 1024).await?;
    serde_json::from_slice(&bytes).context("Invalid GitHub response")
}

fn field<'a>(obj: &'a Value, key: &str) -> Result<&'a str> {
    obj[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .with_context(|| format!("Missing GitHub field {key}"))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with(['-', '.'])
        && !name.contains("..")
        && name
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b"._-".contains(&ch))
}

fn valid_branch(branch: &str) -> bool {
    branch.len() <= 255
        && branch
            .split('/')
            .all(|part| valid_name(part) && !part.ends_with('.') && !part.ends_with(".lock"))
}

fn sha(value: &str) -> Result<()> {
    ensure!(
        value.len() == 40 && value.bytes().all(|b| b.is_ascii_hexdigit()),
        "Expected a full commit SHA"
    );
    Ok(())
}

/// A remote is untrusted local configuration. Do not send credentials to a host
/// named by its URL until that host is explicitly selected for the GitHub CLI.
fn remote_slug(url: &str, enterprise: Option<&str>) -> Result<(String, String)> {
    let (host, path) = if let Some(path) = url.strip_prefix("git@") {
        path.split_once(':')
    } else {
        url.strip_prefix("https://")
            .or_else(|| url.strip_prefix("ssh://git@"))
            .and_then(|s| s.split_once('/'))
    }
    .context("Expected an SSH or HTTPS GitHub remote without credentials")?;
    let (owner, name) = path
        .trim_end_matches('/')
        .split_once('/')
        .context("Expected owner/repository")?;
    let name = name.strip_suffix(".git").unwrap_or(name);
    ensure!(
        valid_name(host) && valid_name(owner) && valid_name(name),
        "Ambiguous GitHub remote"
    );
    ensure!(
        host.eq_ignore_ascii_case("github.com")
            || enterprise.is_some_and(|h| h.eq_ignore_ascii_case(host)),
        "Select an enterprise host explicitly via GH_HOST"
    );
    Ok((host.to_ascii_lowercase(), format!("{owner}/{name}")))
}

pub(super) async fn remote_names(root: &Path) -> Result<Vec<String>> {
    // Never expose remote URLs, which can contain credentials.
    Ok(git(root, &["remote"])
        .await?
        .lines()
        .filter(|name| valid_name(name))
        .map(str::to_owned)
        .collect())
}

async fn remote_target(root: &Path, name: &str, push: bool) -> Result<(String, String)> {
    ensure!(valid_name(name), "Invalid remote name");
    let mut args = vec!["remote", "get-url", "--all"];
    if push {
        args.push("--push");
    }
    args.push(name);
    let url = git(root, &args).await?;
    ensure!(
        url.lines().count() == 1,
        "Select a remote with a single destination"
    );
    remote_slug(&url, std::env::var("GH_HOST").ok().as_deref())
}

pub(crate) async fn bind(root: &Path, remote: &str, branch: &str) -> Result<Binding> {
    let top = git(root, &["rev-parse", "--show-toplevel"]).await?;
    ensure!(
        Path::new(&top).canonicalize()? == root.canonicalize()?,
        "Select the workspace at the Git repository root"
    );
    let chosen = if remote.is_empty() {
        let names = git(root, &["remote"]).await?;
        ensure!(!names.is_empty(), "No Git remote configured");
        ensure!(
            names.lines().count() == 1,
            "Select a unique GitHub remote explicitly"
        );
        names
    } else {
        remote.to_owned()
    };
    let (host, repo) = remote_target(root, &chosen, false).await?;
    let (user, info) = tokio::try_join!(api(root, &host, "user", None), async {
        api(root, &host, &format!("repos/{repo}"), None).await
    })?;
    ensure!(
        field(&info, "full_name")?.eq_ignore_ascii_case(&repo),
        "Repository moved; review remote binding"
    );
    ensure!(
        info["fork"] != true || !remote.is_empty(),
        "Select an explicit target remote for a fork"
    );
    let login = field(&user, "login")?.to_owned();
    let repo_id = info["id"].as_u64().context("Missing repository ID")?;
    let default_branch = field(&info, "default_branch")?.to_owned();
    let branch = if branch.is_empty() {
        default_branch.clone()
    } else {
        branch.to_owned()
    };
    ensure!(valid_branch(&branch), "Invalid target branch");
    let head = api(
        root,
        &host,
        &format!("repos/{repo}/git/ref/heads/{branch}"),
        None,
    )
    .await?;
    ensure!(
        head["ref"] == format!("refs/heads/{branch}") && head["object"]["type"] == "commit",
        "Target branch not found"
    );
    let base_sha = field(&head["object"], "sha")?.to_owned();
    sha(&base_sha)?;
    Ok(Binding {
        host,
        repo,
        repo_id,
        login,
        remote: chosen,
        branch,
        default_branch,
        base_sha,
    })
}

async fn graphql(root: &Path, b: &Binding, selection: &str) -> Result<Value> {
    let (owner, name) = b.repo.split_once('/').context("Invalid repository")?;
    let query = format!(
        "query($owner:String!, $name:String!){{viewer{{login}} repository(owner:$owner,name:$name){{databaseId {selection}}}}}"
    );
    let result = api(
        root,
        &b.host,
        "graphql",
        Some(json!({"query":query,"variables":{"owner":owner,"name":name}})),
    )
    .await?;
    ensure!(
        result["errors"].is_null()
            && result["data"]["viewer"]["login"] == b.login
            && result["data"]["repository"]["databaseId"] == b.repo_id,
        "Cannot confirm GitHub data or actor"
    );
    Ok(result["data"]["repository"].clone())
}

// The list and single-item checks use precisely the same fields, including
// changes to labels, milestone and recent discussion, excluding PR link churn.
const FIELDS:&str = "id number title body authorAssociation state updatedAt url milestone{id}
    labels(first:100){pageInfo{hasNextPage} nodes{name}}
    closedByPullRequestsReferences(first:100){pageInfo{hasNextPage} nodes{number repository{databaseId}}}
    comments(last:3){totalCount nodes{id body url}}";

fn bounded(value: &str, count: usize) -> String {
    value.chars().take(count).collect()
}

fn parse_issue(b: &Binding, number: u64, i: &Value) -> Result<Issue> {
    ensure!(
        i["number"] == number
            && i["labels"]["pageInfo"]["hasNextPage"] == false
            && i["closedByPullRequestsReferences"]["pageInfo"]["hasNextPage"] == false,
        "Incomplete GitHub issue or link data"
    );
    let mut labels = i["labels"]["nodes"]
        .as_array()
        .context("Missing labels")?
        .iter()
        .map(|v| field(v, "name").map(str::to_owned))
        .collect::<Result<Vec<_>>>()?;
    labels.sort();
    let mut linked_prs = Vec::new();
    for pr in i["closedByPullRequestsReferences"]["nodes"]
        .as_array()
        .context("Missing PR references")?
    {
        // An open PR in another repository cannot be owned by this run.
        let n = pr["number"]
            .as_u64()
            .filter(|n| *n > 0)
            .context("Missing PR number")?;
        linked_prs.push(if pr["repository"]["databaseId"] == b.repo_id {
            n
        } else {
            0
        });
    }
    let mut body = bounded(i["body"].as_str().context("Missing issue body")?, 12_000);
    for comment in i["comments"]["nodes"]
        .as_array()
        .context("Missing issue comments")?
    {
        body.push_str("\n\n[Issue comment]\n");
        body.push_str(&bounded(
            comment["body"].as_str().context("Missing comment body")?,
            2_000,
        ));
    }
    // URLs identify our own receipt but must not invalidate existing issue hashes.
    let mut comments = i["comments"].clone();
    let nodes = comments["nodes"]
        .as_array_mut()
        .context("Missing comment list")?;
    let last_comment_url = nodes
        .last()
        .and_then(|c| c["url"].as_str())
        .map(str::to_owned);
    for comment in nodes {
        if let Some(obj) = comment.as_object_mut() {
            obj.remove("url");
        }
    }
    let material = json!([
        i["id"],
        i["title"],
        i["body"],
        i["state"],
        labels,
        i["milestone"],
        comments
    ]);
    let mut result = Issue {
        number,
        title: field(i, "title")?.to_owned(),
        body,
        last_comment_url,
        updated_at: field(i, "updatedAt")?.to_owned(),
        url: field(i, "url")?.to_owned(),
        fingerprint: format!("{:x}", Sha256::digest(serde_json::to_vec(&material)?)),
        open: i["state"] == "OPEN",
        labels,
        member: matches!(
            i["authorAssociation"].as_str(),
            Some("MEMBER" | "OWNER" | "COLLABORATOR")
        ),
        linked_prs,
        blocked: false,
    };
    result.blocked = result.blocked_except(None);
    Ok(result)
}

pub(super) async fn details(root: &Path, b: &Binding, numbers: &[u64]) -> Result<Vec<Issue>> {
    let mut items = Vec::with_capacity(numbers.len());
    for batch in numbers.chunks(8) {
        let fields = batch
            .iter()
            .map(|n| format!("i{n}:issue(number:{n}){{{FIELDS}}}"))
            .collect::<Vec<_>>()
            .join(" ");
        let result = graphql(root, b, &fields).await?;
        for &n in batch {
            items.push(parse_issue(b, n, &result[format!("i{n}")])?);
        }
    }
    Ok(items)
}

pub(crate) async fn issue(root: &Path, b: &Binding, number: u64) -> Result<Issue> {
    details(root, b, &[number])
        .await?
        .pop()
        .context("Missing issue data")
}

fn issue_numbers(rows: &Value) -> Result<Vec<u64>> {
    rows.as_array()
        .context("Missing issue page")?
        .iter()
        .filter(|row| row.get("pull_request").is_none())
        .map(|row| {
            row["number"]
                .as_u64()
                .filter(|n| *n > 0)
                .context("Incomplete issue list")
        })
        .collect()
}

pub(crate) async fn issues(root: &Path, b: &Binding, page: u32, per_page: u32) -> Result<Page> {
    ensure!(
        page > 0 && (1..=100).contains(&per_page),
        "Invalid issue page"
    );
    let path = format!(
        "repos/{}/issues?state=open&sort=created&direction=desc&per_page={per_page}&page={page}",
        b.repo
    );
    let rows = api(root, &b.host, &path, None).await?;
    let numbers = issue_numbers(&rows)?;
    // A full page can consist entirely of pull requests. Advance by remote
    // rows, not by the count of issues that pass the local filter.
    let next_page = if rows
        .as_array()
        .is_some_and(|v| v.len() >= per_page as usize)
    {
        Some(page.checked_add(1).context("Issue page overflow")?)
    } else {
        None
    };
    let issues = details(root, b, &numbers).await?;
    Ok(Page { issues, next_page })
}

/// Read a blob from the approved commit, never from a live workspace.
pub(crate) async fn source(root: &Path, b: &Binding, path: &str) -> Result<String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    sha(&b.base_sha)?;
    ensure!(readable_path(path), "Expected a relative repository path");
    let spec = format!("{}:{path}", b.base_sha);
    let bytes = if let Ok(local) = command(
        root,
        "git",
        &["--no-replace-objects", "cat-file", "blob", &spec],
        None,
        512 * 1024,
    )
    .await
    {
        local
    } else {
        let data = api(
            root,
            &b.host,
            &format!("repos/{}/contents/{path}?ref={}", b.repo, b.base_sha),
            None,
        )
        .await?;
        ensure!(
            data["type"] == "file" && data["encoding"] == "base64" && data["path"] == path,
            "Unavailable source blob"
        );
        let content = data["content"]
            .as_str()
            .context("Missing source content")?
            .replace('\n', "");
        ensure!(content.len() <= 700 * 1024, "Source file too large");
        STANDARD.decode(content)?
    };
    Ok(String::from_utf8(bytes)?)
}

fn readable_path(path: &str) -> bool {
    super::policy::safe_path(path)
        && path.split('/').all(|p| {
            !matches!(p, "" | "." | ".." | ".git")
                && p.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        })
}

fn regular_blob(mode: &str, kind: &str) -> bool {
    kind == "blob" && matches!(mode, "100644" | "100755")
}

fn paths_from_git(output: &[u8]) -> Result<Vec<String>> {
    let mut paths = Vec::new();
    for record in output.split(|&byte| byte == 0).filter(|s| !s.is_empty()) {
        let Ok(line) = std::str::from_utf8(record) else {
            continue;
        };
        let (meta, path) = line.split_once('\t').context("Malformed Git tree entry")?;
        let mut parts = meta.split(' ');
        if regular_blob(
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
        ) && readable_path(path)
        {
            paths.push(path.to_owned());
        }
    }
    Ok(paths)
}

/// Provide only regular files from this commit. Never traverse a live symlink,
/// recurse into submodules, or silently accept a truncated tree.
pub(super) async fn tree(root: &Path, b: &Binding) -> Result<Vec<String>> {
    sha(&b.base_sha)?;
    const LIMIT: u64 = 6 * 1024 * 1024;
    let paths = if let Ok(out) = command(
        root,
        "git",
        &[
            "--no-replace-objects",
            "ls-tree",
            "--full-tree",
            "-rz",
            &b.base_sha,
        ],
        None,
        LIMIT,
    )
    .await
    {
        paths_from_git(&out)?
    } else {
        let path = format!("repos/{}/git/trees/{}?recursive=1", b.repo, b.base_sha);
        let result = api(root, &b.host, &path, None).await?;
        ensure!(result["truncated"] == false, "Incomplete repository tree");
        let mut paths = Vec::new();
        for entry in result["tree"]
            .as_array()
            .context("Missing repository tree")?
        {
            let path = field(entry, "path")?;
            if regular_blob(field(entry, "mode")?, field(entry, "type")?) && readable_path(path) {
                paths.push(path.to_owned());
            }
        }
        paths
    };
    ensure!(
        paths.len() <= 100_000 && paths.iter().map(String::len).sum::<usize>() <= LIMIT as usize,
        "Repository tree exceeds budget"
    );
    Ok(paths)
}
