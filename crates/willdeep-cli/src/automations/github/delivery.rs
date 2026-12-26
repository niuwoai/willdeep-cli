use super::*;

/// The runtime owns exactly one branch per issue/run, never the workspace
/// checkout, a tag, or a user-selected branch.
fn branch_issue(branch: &str) -> Result<u64> {
    let (id, run) = branch
        .strip_prefix("willdeep/issue-")
        .and_then(|s| s.split_once('-'))
        .context("Not an automation branch")?;
    ensure!(
        run.len() == 32
            && run
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            && !id.starts_with('0')
            && id.bytes().all(|b| b.is_ascii_digit()),
        "Invalid automation branch"
    );
    Ok(id.parse()?)
}

async fn current(root: &Path, b: &Binding) -> Result<()> {
    ensure!(
        bind(root, &b.remote, &b.branch).await? == *b,
        "Approved repository, actor or base changed"
    );
    Ok(())
}

pub(crate) async fn get_remote_head(
    root: &Path,
    b: &Binding,
    branch: &str,
) -> Result<Option<String>> {
    branch_issue(branch)?;
    ensure!(
        branch != b.branch && branch != b.default_branch,
        "Refusing to write the base or default branch"
    );
    for push in [false, true] {
        let (host, repo) = remote_target(root, &b.remote, push).await?;
        ensure!(
            host == b.host && repo.eq_ignore_ascii_case(&b.repo),
            "Remote destination differs from the approved repository"
        );
    }
    let reference = format!("refs/heads/{branch}");
    let output = git(
        root,
        &["ls-remote", "--refs", "--heads", &b.remote, &reference],
    )
    .await?;
    if output.is_empty() {
        return Ok(None);
    }
    let (commit, name) = output
        .split_once('\t')
        .context("Malformed branch response")?;
    ensure!(name == reference, "Unexpected remote branch");
    sha(commit)?;
    Ok(Some(commit.to_owned()))
}

pub(crate) async fn push(
    root: &Path,
    b: &Binding,
    branch: &str,
    commit: &str,
    previous: Option<&str>,
    issue_hash: &str,
    own_pr: Option<u64>,
) -> Result<()> {
    let number = branch_issue(branch)?;
    sha(commit)?;
    current(root, b).await?;
    let head = get_remote_head(root, b, branch).await?;
    if head.as_deref() == Some(commit) {
        return Ok(());
    }
    ensure!(
        head.as_deref() == previous,
        "Remote branch has diverged; reconcile before pushing"
    );
    if let Some(previous) = previous {
        sha(previous)?;
        git(
            root,
            &[
                "--no-replace-objects",
                "merge-base",
                "--is-ancestor",
                previous,
                commit,
            ],
        )
        .await
        .context("Repair candidate would rewrite published history")?;
    }
    git(
        root,
        &[
            "--no-replace-objects",
            "merge-base",
            "--is-ancestor",
            &b.base_sha,
            commit,
        ],
    )
    .await
    .context("Candidate does not descend from approved base")?;
    // Explicit expected old value closes the read/push race. For an initial
    // push the empty lease requires an absent ref. Never rewrite history.
    let lease = format!(
        "--force-with-lease=refs/heads/{branch}:{}",
        previous.unwrap_or_default()
    );
    let item = issue(root, b, number).await?;
    ensure!(
        item.fingerprint == issue_hash && !item.blocked_except(own_pr),
        "Issue changed before push"
    );
    let refspec = format!("{commit}:refs/heads/{branch}");
    git(
        root,
        &[
            "-c",
            &format!("remote.{}.mirror=false", b.remote),
            "push",
            "--porcelain",
            "--no-follow-tags",
            "--recurse-submodules=no",
            &lease,
            &b.remote,
            &refspec,
        ],
    )
    .await
    .context("Push outcome unconfirmed; check the remote before retrying")?;
    ensure!(
        get_remote_head(root, b, branch).await?.as_deref() == Some(commit),
        "Push not confirmed"
    );
    Ok(())
}

fn confirm_pr(b: &Binding, pr: &Value, branch: &str, commit: &str) -> Result<PullRequest> {
    let number = pr["number"]
        .as_u64()
        .filter(|n| *n > 0)
        .context("Missing pull request number")?;
    ensure!(
        pr["state"] == "open"
            && pr["head"]["repo"]["id"] == b.repo_id
            && pr["head"]["ref"] == branch
            && pr["head"]["sha"] == commit
            && pr["base"]["repo"]["id"] == b.repo_id
            && pr["base"]["ref"] == b.branch
            && pr["base"]["sha"] == b.base_sha,
        "Pull request identity or state changed; manual reconciliation required"
    );
    Ok(PullRequest {
        number,
        url: field(pr, "html_url")?.to_owned(),
    })
}

pub(crate) async fn find_pr(
    root: &Path,
    b: &Binding,
    branch: &str,
    commit: &str,
) -> Result<Option<PullRequest>> {
    branch_issue(branch)?;
    sha(commit)?;
    let owner = b.repo.split_once('/').context("Invalid repository")?.0;
    // Include closed PRs and all base branches. A closed or redirected PR is
    // operator intent, not a reason to silently create a replacement.
    let path = format!(
        "repos/{}/pulls?head={owner}:{branch}&state=all&per_page=2",
        b.repo
    );
    let result = api(root, &b.host, &path, None).await?;
    match result
        .as_array()
        .context("Invalid PR search response")?
        .as_slice()
    {
        [] => Ok(None),
        [pr] => confirm_pr(b, pr, branch, commit).map(Some),
        _ => bail!("Multiple PRs for the same source branch; reconcile manually"),
    }
}

fn pr_body(b: &Binding, number: u64, body: &str) -> Result<String> {
    // Only the host can add a closing reference. Treat untrusted links, issue
    // text and test output as data even when included in the review summary.
    let keywords = regex::Regex::new(
        r"(?i)\b(close[sd]?|fix(?:e[sd])?|resolve[sd]?)\b(\s*:?\s*)([#\w./-]+#|#|https?://|gh-)",
    )?;
    let clean = keywords.replace_all(body, "$1 (reference) $3");
    let action = if b.branch == b.default_branch {
        "Closes"
    } else {
        "Refs"
    };
    Ok(format!("{clean}\n\n{action} #{number}"))
}

pub(crate) async fn comment_issue(
    root: &Path,
    b: &Binding,
    number: u64,
    expected_hash: &str,
    body: &str,
    authorized: impl FnOnce() -> Result<bool>,
) -> Result<String> {
    ensure!(number > 0, "Invalid issue number");
    let trimmed = body.trim();
    ensure!(
        !trimmed.is_empty() && trimmed.len() <= 32_000,
        "Invalid issue comment body"
    );
    let sanitized = willdeep_core::judge::redact_credentials_preserving_layout(trimmed);
    current(root, b).await?;
    let latest = issue(root, b, number).await?;
    ensure!(
        !latest.blocked && latest.fingerprint == expected_hash,
        "Issue changed before posting. Refresh the inbox."
    );
    ensure!(authorized()?, "Comment permission expired");
    let response = api(
        root,
        &b.host,
        &format!("repos/{}/issues/{number}/comments", b.repo),
        Some(json!({ "body": sanitized })),
    )
    .await
    .context("Failed to post clarification comment on GitHub issue")?;
    Ok(field(&response, "html_url")?.to_owned())
}

pub(crate) async fn publish(
    root: &Path,
    b: &Binding,
    run: &super::super::Run,
    title: &str,
    body: &str,
) -> Result<PullRequest> {
    let (branch, commit) = (run.branch.as_str(), run.head_sha.as_str());
    let issue_hash = run.item.issue_hash.as_str();
    let companions = &run.companions;
    let number = branch_issue(branch)?;
    sha(commit)?;
    current(root, b).await?;
    ensure!(
        get_remote_head(root, b, branch).await?.as_deref() == Some(commit),
        "Push not confirmed"
    );
    let existing = find_pr(root, b, branch, commit).await?;
    let item = issue(root, b, number).await?;
    ensure!(
        item.fingerprint == issue_hash
            && !item.blocked_except(existing.as_ref().map(|pr| pr.number)),
        "Issue already claimed or no longer open"
    );
    if let Some(pr) = existing {
        return Ok(pr);
    }
    ensure!(
        !title.trim().is_empty()
            && title.chars().count() <= 256
            && !title.contains(['\n', '\r'])
            && body.len() <= 60_000,
        "Invalid PR title or body"
    );
    let mut description = pr_body(b, number, body)?;
    let action = if b.branch == b.default_branch {
        "Closes"
    } else {
        "Refs"
    };
    for extra in companions {
        let n = extra.issue.number;
        let fresh = issue(root, b, n).await?;
        ensure!(
            fresh.fingerprint == extra.issue_hash && !fresh.blocked_except(None),
            "Batch issue changed before publication"
        );
        description.push_str(&format!("\n{action} #{n}"));
    }
    let payload = json!({"title":title,"body":description,"head":branch,"base":b.branch});
    let response = api(
        root,
        &b.host,
        &format!("repos/{}/pulls", b.repo),
        Some(payload),
    )
    .await
    .context("PR creation outcome unknown; reconcile the source branch before retrying")?;
    let created = confirm_pr(b, &response, branch, commit)?;
    let found = find_pr(root, b, branch, commit)
        .await?
        .context("PR creation has not been confirmed")?;
    ensure!(found == created, "PR result changed during verification");
    Ok(found)
}

fn check_result(rollup: &Value) -> Result<Checks> {
    if rollup.is_null() {
        return Ok(Checks::Missing);
    }
    let contexts = &rollup["contexts"];
    ensure!(
        contexts["pageInfo"]["hasNextPage"] == false,
        "Incomplete CI checks"
    );
    let nodes = contexts["nodes"].as_array().context("No CI contexts")?;
    let mut missing = nodes.is_empty();
    let mut pending = false;
    let mut failed = vec![];
    for node in nodes {
        let (name, state) = match node["__typename"].as_str() {
            Some("CheckRun") => {
                if node["status"] != "COMPLETED" {
                    pending = true;
                    continue;
                }
                (field(node, "name")?, field(node, "conclusion")?)
            }
            Some("StatusContext") => (field(node, "context")?, field(node, "state")?),
            _ => bail!("Unknown CI provider result"),
        };
        match state {
            "SUCCESS" => (),
            "PENDING" | "EXPECTED" => pending = true,
            "FAILURE" | "ERROR" | "TIMED_OUT" => failed.push(bounded(name, 120)),
            // Cancelled, skipped, neutral, disabled and unknown outcomes are
            // neither a passing test nor grounds for another paid model run.
            _ => missing = true,
        }
    }
    Ok(if !failed.is_empty() {
        Checks::Failed(failed.join(", "))
    } else if pending {
        Checks::Pending
    } else if missing {
        Checks::Missing
    } else {
        Checks::Passed
    })
}

pub(crate) async fn checks(
    root: &Path,
    b: &Binding,
    number: u64,
    branch: &str,
    commit: &str,
) -> Result<Checks> {
    branch_issue(branch)?;
    sha(commit)?;
    let selection =
        format!("pullRequest(number:{number}){}",
        "{ state baseRefName baseRefOid headRefOid headRefName headRepository{databaseId} commits(last:1){nodes{commit{oid
            statusCheckRollup{contexts(first:100){pageInfo{hasNextPage} nodes{__typename
                ... on CheckRun{name status conclusion}
                ... on StatusContext{context state}
            }}}
        }}} }");
    let result = graphql(root, b, &selection).await?;
    candidate_checks(&result["pullRequest"], b, branch, commit)
}

pub(crate) async fn merge_ready(
    root: &Path,
    b: &Binding,
    number: u64,
    branch: &str,
    head: &str,
    issues: &[u64],
) -> Result<bool> {
    current(root, b).await?;
    let path = format!("repos/{}/pulls/{number}", b.repo);
    let pr = api(root, &b.host, &path, None).await?;
    ensure!(
        confirm_pr(b, &pr, branch, head)?.number == number && pr["draft"] == false,
        "PR identity or draft status changed"
    );
    let action = if b.branch == b.default_branch {
        "Closes"
    } else {
        "Refs"
    };
    let links = issues
        .iter()
        .map(|n| format!("{action} #{n}"))
        .collect::<Vec<_>>()
        .join("\n");
    let body = field(&pr, "body")?;
    let prefix = body.strip_suffix(&links).context("PR issue list changed")?;
    ensure!(
        !regex::Regex::new(r"(?i)\b(close[sd]?|fix(?:e[sd])?|resolve[sd]?)\b")?.is_match(prefix),
        "Unexpected PR closing reference"
    );
    Ok(pr["mergeable"] == true
        && pr["mergeable_state"] == "clean"
        && matches!(checks(root, b, number, branch, head).await?, Checks::Passed))
}

pub(crate) async fn merge(root: &Path, b: &Binding, number: u64, head: &str) -> Result<()> {
    sha(head)?;
    let path = format!("repos/{}/pulls/{number}", b.repo);
    let payload = serde_json::to_vec(&json!({"sha":head,"merge_method":"merge"}))?;
    let result = command(
        root,
        "gh",
        &[
            "api",
            "--hostname",
            &b.host,
            "--method",
            "PUT",
            &format!("{path}/merge"),
            "--input",
            "-",
        ],
        Some(&payload),
        64 * 1024,
    )
    .await?;
    let receipt: Value = serde_json::from_slice(&result)?;
    ensure!(receipt["merged"] == true, "Merge not confirmed");
    Ok(())
}

pub(crate) async fn confirm_merge(
    root: &Path,
    b: &Binding,
    number: u64,
    branch: &str,
    head: &str,
) -> Result<()> {
    branch_issue(branch)?;
    sha(head)?;
    let pr = api(
        root,
        &b.host,
        &format!("repos/{}/pulls/{number}", b.repo),
        None,
    )
    .await?;
    ensure!(
        pr["number"] == number
            && pr["merged"] == true
            && pr["state"] == "closed"
            && pr["head"]["repo"]["id"] == b.repo_id
            && pr["base"]["repo"]["id"] == b.repo_id
            && pr["head"]["sha"] == head
            && pr["head"]["ref"] == branch
            && pr["base"]["ref"] == b.branch,
        "Merge outcome unknown; do not repeat the write"
    );
    Ok(())
}

fn candidate_checks(pr: &Value, b: &Binding, branch: &str, commit: &str) -> Result<Checks> {
    let last = &pr["commits"]["nodes"][0]["commit"];
    ensure!(
        pr["state"] == "OPEN"
            && pr["baseRefName"] == b.branch
            && pr["baseRefOid"] == b.base_sha
            && pr["headRefName"] == branch
            && pr["headRefOid"] == commit
            && pr["headRepository"]["databaseId"] == b.repo_id
            && last["oid"] == commit,
        "Pull request changed while checking CI"
    );
    check_result(&last["statusCheckRollup"])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automations::github::tests::binding;

    #[test]
    fn writes_are_limited_to_generated_issue_branches() {
        let name = "willdeep/issue-24-11111111111111111111111111111111";
        assert_eq!(branch_issue(name).unwrap(), 24);
        for bad in [
            "main",
            "--all",
            "refs/tags/1",
            "willdeep/issue-1-abc",
            "willdeep/issue-0-11111111111111111111111111111111",
            "willdeep/issue-24-11111111111111111111111111111111:main",
        ] {
            assert!(branch_issue(bad).is_err());
        }
    }

    #[test]
    fn same_sha_on_another_branch_or_fork_is_not_delivery() {
        let b = binding();
        let candidate = "a".repeat(40);
        let pr = json!({"number":42,"html_url":"https://github.com/test/app/pull/42","state":"open",
          "head":{"repo":{"id":b.repo_id},"ref":"feature","sha":candidate},
          "base":{"repo":{"id":b.repo_id},"ref":b.branch,"sha":b.base_sha}});
        assert_eq!(
            confirm_pr(&b, &pr, "feature", &candidate).unwrap().number,
            42
        );
        for path in [
            "/head/repo/id",
            "/head/ref",
            "/head/sha",
            "/base/repo/id",
            "/base/ref",
            "/base/sha",
            "/state",
        ] {
            let mut edited = pr.clone();
            *edited.pointer_mut(path).unwrap() = json!("different");
            assert!(confirm_pr(&b, &edited, "feature", &candidate).is_err());
        }
    }

    #[test]
    fn only_the_selected_issue_can_be_marked_as_closing() {
        let mut b = binding();
        let body =
            "Fixed #41, ResoLves: owner/other#77, close https://github.com/test/app/issues/2";
        let closing = pr_body(&b, 12, body).unwrap();
        assert!(closing.ends_with("Closes #12"));
        assert!(!closing.contains("Fixed #41"));
        assert!(!closing.contains("ResoLves: owner/other#77"));
        b.branch = "feature".to_owned();
        assert!(pr_body(&b, 12, "").unwrap().ends_with("Refs #12"));
    }

    #[test]
    fn checks_pin_base_head_and_repository_even_when_ci_is_green() {
        let b = binding();
        let sha = "e".repeat(40);
        let pr = json!({"state":"OPEN", "baseRefName":b.branch, "baseRefOid":b.base_sha,
        "headRefName":"candidate", "headRefOid":sha, "headRepository":{"databaseId":b.repo_id},
        "commits":{"nodes":[{"commit":{"oid":sha,"statusCheckRollup":{"contexts":{
            "pageInfo":{"hasNextPage":false},"nodes":[{"__typename":"StatusContext","context":"build","state":"SUCCESS"}]
        }}}}]}});
        assert_eq!(
            candidate_checks(&pr, &b, "candidate", &sha).unwrap(),
            Checks::Passed
        );
        for key in [
            "/state",
            "/baseRefName",
            "/baseRefOid",
            "/headRefName",
            "/headRefOid",
            "/headRepository/databaseId",
            "/commits/nodes/0/commit/oid",
        ] {
            let mut changed = pr.clone();
            *changed.pointer_mut(key).unwrap() = json!("other");
            assert!(
                candidate_checks(&changed, &b, "candidate", &sha).is_err(),
                "{key}"
            );
        }
    }

    #[test]
    fn incomplete_or_skipped_checks_cannot_pass() {
        let mut rollup = json!({"contexts":{"pageInfo":{"hasNextPage":false},"nodes":[
            {"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"SUCCESS"},
            {"__typename":"StatusContext","context":"build","state":"SUCCESS"}
        ]}});
        assert_eq!(check_result(&rollup).unwrap(), Checks::Passed);
        rollup["contexts"]["nodes"][0]["conclusion"] = json!("SKIPPED");
        assert_eq!(check_result(&rollup).unwrap(), Checks::Missing);
        rollup["contexts"]["nodes"][1]["state"] = json!("PENDING");
        assert_eq!(check_result(&rollup).unwrap(), Checks::Pending);
        rollup["contexts"]["nodes"][1]["state"] = json!("FAILURE");
        assert_eq!(
            check_result(&rollup).unwrap(),
            Checks::Failed("build".into())
        );
        rollup["contexts"]["pageInfo"]["hasNextPage"] = json!(true);
        assert!(check_result(&rollup).is_err());
    }
}
