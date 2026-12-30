//! Pull requests and GitHub issues (F176, F191, F199): `src/pr.rs`.
//!
//! Included with `#[path]` so it builds before `src/lib.rs` declares the module. Every host
//! program (`gh`, `glab`, `az`, `curl`) is one tiny stand-in compiled here and copied under that
//! name into the test's own folder, where it reads its answers and logs its arguments and standard
//! input. No network, no real credential, no real account. Only `git` is real, on a throwaway
//! repository with a made-up remote.

use entomatica::util;

#[path = "../src/program.rs"]
#[allow(dead_code)]
mod program;

#[path = "../src/pr.rs"]
#[allow(dead_code)]
mod pr;

use pr::{BitbucketAuth, Client, CreateOptions, ErrorKind, Host, ListOptions, Secret, Tools};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use tempfile::TempDir;

const FAKE_TOKEN: &str = "fake-bitbucket-token-test-only-0123456789";

const STANDIN: &str = r##"
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};

fn esc(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '"' => o.push_str("\\\""),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o
}

fn main() {
    let exe = env::current_exe().unwrap();
    let dir = exe.parent().unwrap().to_path_buf();
    let stem = exe.file_stem().unwrap().to_string_lossy().to_ascii_lowercase();
    let args: Vec<String> = env::args().skip(1).collect();
    let mut input = String::new();
    let _ = io::stdin().read_to_string(&mut input);
    let key = if stem == "curl" {
        let method = input
            .lines()
            .find_map(|l| l.strip_prefix("request = "))
            .map(|m| m.trim().trim_matches('"').to_owned())
            .unwrap_or_else(|| "GET".to_owned());
        format!("curl.{method}")
    } else {
        let words: Vec<&str> = args.iter().take_while(|a| !a.starts_with('-')).take(3).map(|s| s.as_str()).collect();
        format!("{stem}.{}", words.join("-"))
    };
    let quoted: Vec<String> = args.iter().map(|a| format!("\"{}\"", esc(a))).collect();
    let mut log = OpenOptions::new().create(true).append(true).open(dir.join(format!("{stem}.log"))).unwrap();
    writeln!(log, "{{\"key\":\"{}\",\"args\":[{}],\"stdin\":\"{}\"}}", esc(&key), quoted.join(","), esc(&input)).unwrap();
    let out = fs::read_to_string(dir.join(format!("{key}.out"))).ok();
    let err = fs::read_to_string(dir.join(format!("{key}.err"))).ok();
    let code: Option<i32> = fs::read_to_string(dir.join(format!("{key}.code"))).ok().and_then(|c| c.trim().parse().ok());
    if out.is_none() && err.is_none() && code.is_none() {
        eprintln!("stand-in has no answer for {key}");
        std::process::exit(3);
    }
    if let Some(o) = out { print!("{o}"); }
    if let Some(e) = err { eprint!("{e}"); }
    std::process::exit(code.unwrap_or(0));
}
"##;

struct Built {
    _dir: TempDir,
    bin: PathBuf,
}

fn built() -> &'static Built {
    static BIN: OnceLock<Built> = OnceLock::new();
    BIN.get_or_init(|| {
        let exe_dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
        let dir = tempfile::Builder::new().prefix("ento-pr-bin-").tempdir_in(exe_dir).unwrap();
        let src = dir.path().join("standin.rs");
        fs::write(&src, STANDIN).unwrap();
        let bin = dir.path().join(format!("standin{}", std::env::consts::EXE_SUFFIX));
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let mut cmd = Command::new(rustc);
        let out = program::windowless(&mut cmd)
            .args(["--edition=2021", "-o"])
            .arg(&bin)
            .arg(&src)
            .stdin(Stdio::null())
            .output()
            .expect("rustc runs");
        assert!(out.status.success(), "stand-in did not compile:\n{}", String::from_utf8_lossy(&out.stderr));
        Built { _dir: dir, bin }
    })
}

/// One test's folder: the project the programs run in, and stand-ins named as asked.
struct Place {
    dir: TempDir,
}

impl Place {
    fn new() -> Place {
        let exe_dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
        Place { dir: tempfile::Builder::new().prefix("ento-pr-place-").tempdir_in(exe_dir).unwrap() }
    }
    fn path(&self) -> &Path {
        self.dir.path()
    }
    fn program(&self, name: &str) -> PathBuf {
        let p = self.path().join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        if !p.exists() {
            // Linked, not copied: a copy is open for writing for a moment, and a program another test
            // starts just then keeps it so, which Linux answers with "Text file busy".
            fs::hard_link(&built().bin, &p).or_else(|_| fs::copy(&built().bin, &p).map(|_| ())).unwrap();
        }
        p
    }
    fn answer(&self, key: &str, out: &str) {
        fs::write(self.path().join(format!("{key}.out")), out).unwrap();
    }
    fn refuse(&self, key: &str, code: i32, err: &str) {
        fs::write(self.path().join(format!("{key}.code")), code.to_string()).unwrap();
        fs::write(self.path().join(format!("{key}.err")), err).unwrap();
    }
    fn log(&self, stem: &str) -> Vec<Value> {
        fs::read_to_string(self.path().join(format!("{stem}.log")))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).expect("log line is JSON"))
            .collect()
    }
    fn client(&self, remote_url: &str, tools: Tools) -> Client {
        let repo = pr::parse_remote_url(remote_url, None, "origin").expect("remote parses");
        Client::new(self.path(), repo, tools)
    }
}

fn args_of(entry: &Value) -> Vec<String> {
    entry["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap().to_owned()).collect()
}

#[test]
fn remote_urls_name_each_host_and_drop_credentials() {
    let gh = pr::parse_remote_url("https://x-access-token:ghp_secret@github.com/example/widgets.git", None, "origin").unwrap();
    assert_eq!((gh.host, gh.name_with_owner.as_str(), gh.url.as_str()), (Host::Github, "example/widgets", "https://github.com/example/widgets"));
    assert!(!serde_json::to_string(&gh).unwrap().contains("ghp_secret"));

    let gl = pr::parse_remote_url("git@gitlab.example.com:group/sub/tool.git", None, "upstream").unwrap();
    assert_eq!((gl.host, gl.org.as_str(), gl.repo_name.as_str(), gl.remote.as_str()), (Host::Gitlab, "group/sub", "tool", "upstream"));

    let az = pr::parse_remote_url("https://example@dev.azure.com/org/My%20Project/_git/repo", None, "origin").unwrap();
    assert_eq!((az.host, az.project.as_deref(), az.url.as_str()), (Host::Azure, Some("My Project"), "https://dev.azure.com/org/My%20Project/_git/repo"));
    let az_ssh = pr::parse_remote_url("git@ssh.dev.azure.com:v3/org/proj/repo", None, "origin").unwrap();
    assert_eq!(az_ssh.name_with_owner, "org/proj/repo");
    let vs = pr::parse_remote_url("https://org.visualstudio.com/DefaultCollection/proj/_git/repo", None, "origin").unwrap();
    assert_eq!(vs.name_with_owner, "org/proj/repo");
    for (host, expected_org) in [
        ("contoso.visualstudio.com", "contoso"),
        ("microsoft.visualstudio.com", "microsoft"),
        ("widgets.visualstudio.com", "widgets"),
    ] {
        let parsed = pr::parse_remote_url(&format!("https://{host}/proj/_git/repo"), None, "origin").unwrap();
        assert_eq!(parsed.org, expected_org, "org mangled for {host}");
    }

    let bb = pr::parse_remote_url("ssh://git@bitbucket.org/team/app.git", None, "origin").unwrap();
    assert_eq!((bb.host, bb.name_with_owner.as_str()), (Host::Bitbucket, "team/app"));

    assert!(pr::parse_remote_url("https://git.example.com/a/b.git", None, "origin").is_none());
    assert_eq!(pr::parse_remote_url("https://git.example.com/a/b.git", Some(Host::Gitlab), "origin").unwrap().host, Host::Gitlab);
    assert!(pr::parse_remote_url("C:\\repos\\thing", None, "origin").is_none());
    assert!(pr::parse_remote_url("/srv/git/thing.git", None, "origin").is_none());

    assert_eq!(pr::parse_pr_number_from_url("https://github.com/example/widgets/pull/42"), Some(42));
    assert_eq!(pr::parse_pr_number_from_url("https://gitlab.com/g/p/-/merge_requests/7/diffs"), Some(7));
    assert_eq!(pr::parse_pr_number_from_url("https://bitbucket.org/t/a/pull-requests/3"), Some(3));
    assert_eq!(pr::parse_pr_number_from_url("https://github.com/example/widgets"), None);
}

#[test]
fn protected_branch_refusals_are_told_from_other_refusals() {
    let protected = [
        "remote: error: GH006: Protected branch update failed for refs/heads/main.\n ! [remote rejected] main -> main (protected branch hook declined)",
        "remote: GitLab: You are not allowed to push code to protected branches on this project.\n ! [remote rejected] main -> main (pre-receive hook declined)",
        " ! [remote rejected] main -> main (TF402455: Pushes to this branch are not permitted; you must use a pull request to update this branch.)",
        "remote: error: GH013: Repository rule violations found for refs/heads/main.\nremote: - Changes must be made through a pull request.",
        "remote: Branch permissions: You can't push to main.\n ! [remote rejected] main -> main (pre-receive hook declined)",
    ];
    for said in protected {
        assert!(pr::is_protected_branch_push_error(said), "should be protected: {said}");
    }
    let other = [
        " ! [rejected]        main -> main (fetch first)\nerror: failed to push some refs",
        " ! [rejected]        main -> main (non-fast-forward)",
        " ! [remote rejected] main -> main (branch is currently checked out)\nremote: error: refusing to update checked out branch; denyCurrentBranch",
        "remote: error: GH013: Repository rule violations found\nremote: - GITHUB PUSH PROTECTION\nremote:   Push cannot contain secrets",
        "fatal: unable to access 'https://github.com/example/widgets.git/': Could not resolve host",
        "",
    ];
    for said in other {
        assert!(!pr::is_protected_branch_push_error(said), "should not be protected: {said}");
    }

    let s = pr::protected_branch_suggestion("origin", "refs/heads/main", "entomatica/12");
    assert_eq!(s.target, "main");
    assert_eq!(s.commands, ["git push -u origin entomatica/12", "entomatica pr create --head entomatica/12 --base main"]);
    assert!(s.text().contains("protected") && s.text().contains("entomatica pr create"));
    assert_eq!(s.json()["kind"], "protected-branch");
}

#[test]
fn detect_reads_the_remote_from_git_without_the_network() {
    let place = Place::new();
    let git = |args: &[&str]| {
        let mut cmd = Command::new(program::find("git".as_ref()).unwrap());
        let out = program::windowless(&mut cmd).args(args).current_dir(place.path()).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q"]);
    git(&["remote", "add", "origin", "https://user:pw@github.com/example/widgets.git"]);
    let client = Client::detect(place.path(), "origin", None, Tools::default()).unwrap();
    assert_eq!((client.repo.host, client.repo.name_with_owner.as_str(), client.repo.default_branch.as_str()), (Host::Github, "example/widgets", "main"));

    let missing = Client::detect(place.path(), "upstream", None, Tools::default()).err().unwrap();
    assert_eq!(pr::error_kind(&missing), ErrorKind::NotSupportedRepo);
    assert!(!format!("{missing:#}").contains("pw@"));
}

#[test]
fn github_list_reads_and_normalizes_pull_requests() {
    let place = Place::new();
    let gh = place.program("gh");
    place.answer(
        "gh.pr-list",
        r#"[{"number":5,"title":"Add widgets","url":"https://github.com/example/widgets/pull/5","state":"OPEN","isDraft":false,
            "author":{"login":"ann"},"headRefName":"feature","baseRefName":"main","reviewDecision":"APPROVED","mergeable":"CONFLICTING",
            "statusCheckRollup":[{"name":"build","status":"COMPLETED","conclusion":"SUCCESS"},{"name":"lint","status":"COMPLETED","conclusion":"FAILURE"}]},
           {"number":"x"}]"#,
    );
    let client = place.client("https://github.com/example/widgets.git", Tools { gh: Some(gh), ..Tools::default() });
    let prs = client.list(&ListOptions { state: "all".into(), limit: 500, search: "widgets".into() }).unwrap();
    assert_eq!(prs.len(), 1);
    let p = &prs[0];
    assert_eq!((p.number, p.author.as_str(), p.review_decision.as_str(), p.mergeable.as_str()), (5, "ann", "APPROVED", "CONFLICTING"));
    assert_eq!((p.checks_state.as_str(), p.checks_summary.as_deref()), ("FAILURE", Some("1 failed, 1/2 passed")));
    let args = args_of(&place.log("gh")[0]);
    assert_eq!(&args[..6], ["pr", "list", "--state", "all", "--limit", "100"]);
    assert!(args.contains(&"--search=widgets".to_owned()));
}

#[test]
fn github_create_sends_the_description_on_stdin_and_reuses_an_open_one() {
    let place = Place::new();
    let gh = place.program("gh");
    place.answer("gh.pr-list", "[]");
    place.answer("gh.pr-create", "Creating pull request for feature into main\nhttps://github.com/example/widgets/pull/9\n");
    let client = place.client("git@github.com:example/widgets.git", Tools { gh: Some(gh), ..Tools::default() });
    let body = "Line one\n\"quoted\" & <odd> --flags";
    let made = client
        .create(&CreateOptions { head: "feature".into(), base: Some("main".into()), title: "-Add widgets".into(), body: body.into(), draft: true, push: false })
        .unwrap();
    assert_eq!((made.number, made.existing, made.url.as_str()), (Some(9), false, "https://github.com/example/widgets/pull/9"));
    let log = place.log("gh");
    let create = log.iter().find(|e| e["key"] == "gh.pr-create").unwrap();
    let args = args_of(create);
    assert!(args.contains(&"--title=-Add widgets".to_owned()) && args.contains(&"--draft".to_owned()) && args.contains(&"--base=main".to_owned()));
    assert!(!args.iter().any(|a| a.contains("Line one")), "description must not be on the command line");
    assert_eq!(create["stdin"], body);

    place.answer("gh.pr-list", r#"[{"number":9,"state":"OPEN","headRefName":"feature","url":"https://github.com/example/widgets/pull/9"}]"#);
    let again = client.create(&CreateOptions { head: "feature".into(), title: "Add widgets".into(), ..CreateOptions::default() }).unwrap();
    assert!(again.existing);
    assert_eq!(place.log("gh").iter().filter(|e| e["key"] == "gh.pr-create").count(), 1, "no second PR is opened");
}

#[test]
fn a_signed_out_host_program_is_reported_as_such() {
    let place = Place::new();
    let gh = place.program("gh");
    place.refuse("gh.pr-list", 4, "To get started with GitHub CLI, please run:  gh auth login\n");
    let client = place.client("https://github.com/example/widgets", Tools { gh: Some(gh), ..Tools::default() });
    let err = client.list(&ListOptions::default()).unwrap_err();
    assert_eq!(pr::error_kind(&err), ErrorKind::NotAuthenticated);
    assert!(err.to_string().contains("gh auth login"));

    let gone = place.client("https://github.com/example/widgets", Tools { gh: Some(place.path().join("no-such-gh")), ..Tools::default() });
    assert_eq!(pr::error_kind(&gone.list(&ListOptions::default()).unwrap_err()), ErrorKind::NotInstalled);
}

#[test]
fn bitbucket_credential_goes_to_curl_on_stdin_only() {
    let place = Place::new();
    let curl = place.program("curl");
    place.answer(
        "curl.GET",
        "{\"values\":[{\"id\":3,\"title\":\"Fix\",\"state\":\"OPEN\",\"links\":{\"html\":{\"href\":\"https://bitbucket.org/team/app/pull-requests/3\"}},\
         \"source\":{\"branch\":{\"name\":\"fix\"}},\"destination\":{\"branch\":{\"name\":\"main\"}},\"author\":{\"display_name\":\"Bo\"},\
         \"participants\":[{\"approved\":true}],\"comment_count\":2}]}\n200",
    );
    let client = place
        .client("https://bitbucket.org/team/app.git", Tools { curl: Some(curl), ..Tools::default() })
        .with_bitbucket_auth(BitbucketAuth::Bearer(Secret::new(FAKE_TOKEN).unwrap()));
    let prs = client.list(&ListOptions::default()).unwrap();
    assert_eq!((prs[0].number, prs[0].author.as_str(), prs[0].review_decision.as_str(), prs[0].comment_count), (3, "Bo", "APPROVED", Some(2)));
    let entry = &place.log("curl")[0];
    assert!(args_of(entry).iter().all(|a| !a.contains(FAKE_TOKEN)), "token on argv");
    assert!(args_of(entry).windows(2).any(|w| w == ["--config", "-"]));
    let stdin = entry["stdin"].as_str().unwrap();
    assert!(stdin.contains(&format!("Authorization: Bearer {FAKE_TOKEN}")));
    assert!(stdin.contains("url = \"https://api.bitbucket.org/2.0/repositories/team/app/pullrequests?pagelen=30&state=OPEN\""));
    assert!(!format!("{client_auth:?}", client_auth = BitbucketAuth::Bearer(Secret::new(FAKE_TOKEN).unwrap())).contains(FAKE_TOKEN));

    place.answer("curl.GET", &format!("{{\"error\":\"bad token {FAKE_TOKEN}\"}}\n500"));
    let err = client.list(&ListOptions::default()).unwrap_err();
    assert!(!format!("{err:#}").contains(FAKE_TOKEN), "token echoed in an error");
    place.answer("curl.GET", "{}\n401");
    assert_eq!(pr::error_kind(&client.list(&ListOptions::default()).unwrap_err()), ErrorKind::NotAuthenticated);
}

#[test]
fn gitlab_and_azure_go_through_their_own_programs() {
    let place = Place::new();
    let glab = place.program("glab");
    place.answer(
        "glab.mr-list",
        r#"[{"iid":11,"title":"Draft: tidy","web_url":"https://gitlab.com/g/p/-/merge_requests/11","state":"opened","source_branch":"tidy",
             "target_branch":"main","author":{"username":"cy"},"head_pipeline":{"id":1,"status":"running"},"user_notes_count":4}]"#,
    );
    let gl = place.client("https://gitlab.com/g/p.git", Tools { glab: Some(glab), ..Tools::default() });
    let mrs = gl.list(&ListOptions { state: "merged".into(), ..ListOptions::default() }).unwrap();
    assert_eq!((mrs[0].number, mrs[0].is_draft, mrs[0].checks_state.as_str(), mrs[0].comment_count), (11, true, "PENDING", Some(4)));
    assert!(args_of(&place.log("glab")[0]).contains(&"--merged".to_owned()));

    let az = place.program("az");
    place.answer("az.repos-pr-list", "[]");
    place.answer("az.repos-pr-create", r#"{"pullRequestId":77,"status":"active"}"#);
    let ado = place.client("https://dev.azure.com/org/proj/_git/repo", Tools { az: Some(az), ..Tools::default() });
    let made = ado.create(&CreateOptions { head: "feat".into(), base: Some("main".into()), title: "Feat".into(), body: "Body".into(), ..CreateOptions::default() }).unwrap();
    assert_eq!((made.number, made.url.as_str()), (Some(77), "https://dev.azure.com/org/proj/_git/repo/pullrequest/77"));
    let args = args_of(place.log("az").iter().find(|e| e["key"] == "az.repos-pr-create").unwrap());
    for want in ["--repository=repo", "--source-branch=feat", "--target-branch=main", "--org=https://dev.azure.com/org", "--project=proj"] {
        assert!(args.contains(&want.to_owned()), "missing {want} in {args:?}");
    }
}

#[test]
fn issue_context_is_read_with_gh_and_bounded() {
    let place = Place::new();
    let gh = place.program("gh");
    let comments: Vec<String> = (1..=20).map(|i| format!(r#"{{"author":{{"login":"u{i}"}},"body":"comment {i}","createdAt":"2026-12-0{}T10:00:00Z"}}"#, i % 9 + 1)).collect();
    place.answer(
        "gh.issue-view-7",
        &format!(
            r#"{{"number":7,"title":"Crash on\nstart","url":"https://github.com/example/widgets/issues/7","state":"OPEN","labels":[{{"name":"bug"}}],
                "body":"{}","comments":[{}]}}"#,
            "x".repeat(30_000),
            comments.join(",")
        ),
    );
    let client = place.client("https://github.com/example/widgets", Tools { gh: Some(gh), ..Tools::default() });
    let d = client.issue(7).unwrap();
    assert_eq!((d.comments.len(), d.total_comments, d.summary.labels.as_slice()), (pr::MAX_ISSUE_COMMENTS, 20, ["bug".to_owned()].as_slice()));
    let block = pr::format_issue_context(&d, 2_000);
    assert!(block.chars().count() <= 2_000);
    assert!(block.starts_with("GitHub issue context (added by Entomatica from linked issue #7)\nIssue: #7 Crash on start (https://github.com/example/widgets/issues/7)"));
    assert!(block.contains("Labels: bug") && block.contains("(truncated)") && block.contains("comment 20") && block.contains("older not shown"));

    let not_github = place.client("https://gitlab.com/g/p", Tools::default());
    assert_eq!(pr::error_kind(&not_github.issue(1).unwrap_err()), ErrorKind::NotSupportedRepo);
}

#[test]
fn azure_normalize_preserves_branch_prefixes() {
    let repo = pr::parse_remote_url("https://dev.azure.com/org/proj/_git/repo", None, "origin").unwrap();
    let raw = serde_json::json!({
        "pullRequestId": 12,
        "title": "Test",
        "status": "active",
        "sourceRefName": "refs/heads/feature/login",
        "targetRefName": "refs/heads/release/1.0"
    });
    let s = pr::normalize_azure(&raw, &repo);
    assert_eq!(s.head_ref_name, "feature/login");
    assert_eq!(s.base_ref_name, "release/1.0");
    let raw2 = serde_json::json!({
        "pullRequestId": 13,
        "title": "Dev",
        "status": "active",
        "sourceRefName": "refs/heads/dev",
        "targetRefName": "refs/heads/hotfix/x"
    });
    let s2 = pr::normalize_azure(&raw2, &repo);
    assert_eq!((s2.head_ref_name.as_str(), s2.base_ref_name.as_str()), ("dev", "hotfix/x"));
}

#[test]
fn self_hosted_bitbucket_refuses_to_send_credentials_to_cloud() {
    let place = Place::new();
    let curl = place.program("curl");
    let repo = pr::parse_remote_url("https://bitbucket.internal.example/team/app.git", Some(Host::Bitbucket), "origin").unwrap();
    let client = Client::new(place.path(), repo, Tools { curl: Some(curl), ..Tools::default() })
        .with_bitbucket_auth(BitbucketAuth::Bearer(Secret::new(FAKE_TOKEN).unwrap()));
    let err = client.list(&ListOptions::default()).unwrap_err();
    assert_eq!(pr::error_kind(&err), ErrorKind::NotSupportedRepo);
    assert!(err.to_string().contains("Bitbucket Cloud"));
    assert!(place.log("curl").is_empty(), "curl must not be called for self-hosted Bitbucket");
    let create_err = client
        .create(&CreateOptions { head: "feat".into(), title: "T".into(), push: true, ..CreateOptions::default() })
        .unwrap_err();
    assert_eq!(pr::error_kind(&create_err), ErrorKind::NotSupportedRepo);
}

#[test]
fn bitbucket_find_escapes_quotes_and_follows_pagination() {
    let place = Place::new();
    let curl = place.program("curl");
    place.answer("curl.GET", "{\"values\":[]}\n200");
    let client = place
        .client("https://bitbucket.org/team/app.git", Tools { curl: Some(curl), ..Tools::default() })
        .with_bitbucket_auth(BitbucketAuth::Bearer(Secret::new(FAKE_TOKEN).unwrap()));
    assert!(client.find_for_branch("feat\"\\x").unwrap().is_none());
    let stdin = place.log("curl")[0]["stdin"].as_str().unwrap().to_owned();
    let want = pr::percent_encode("source.branch.name=\"feat\\\"\\\\x\"");
    assert!(stdin.contains(&want), "expected escaped query {want} in {stdin}");

    let page1_vals: Vec<Value> = (1..=50)
        .map(|i| serde_json::json!({"id": i, "title": format!("PR {i}"), "state": "OPEN", "links": {"html": {"href": format!("https://bitbucket.org/team/app/pull-requests/{i}")}}}))
        .collect();
    let page1 = serde_json::json!({
        "values": page1_vals,
        "next": "https://api.bitbucket.org/2.0/repositories/team/app/pullrequests?pagelen=50&state=OPEN&page=2"
    });
    place.answer("curl.GET", &format!("{page1}\n200"));
    // Second GET returns the same answer file, so verify pagination stopped at target=60 without looping forever.
    let prs = client.list(&ListOptions { limit: 60, ..ListOptions::default() }).unwrap();
    assert_eq!(prs.len(), 60);
    assert!(place.log("curl").len() >= 3, "expected at least 2 list pages after find_for_branch");
}

#[test]
fn gitlab_and_azure_reject_overlong_argv_instead_of_truncating() {
    let place = Place::new();
    let glab = place.program("glab");
    place.answer("glab.mr-list", "[]");
    let gl = place.client("https://gitlab.com/g/p.git", Tools { glab: Some(glab), ..Tools::default() });
    let err = gl
        .create(&CreateOptions { head: "feat".into(), title: "T".into(), body: "a".repeat(pr::BODY_CAP + 1), ..CreateOptions::default() })
        .unwrap_err();
    assert!(err.to_string().contains("20000"), "{err}");

    let quoted_body = "\"".repeat(18_000);
    let err = gl
        .create(&CreateOptions { head: "feat".into(), title: "T".into(), body: quoted_body, ..CreateOptions::default() })
        .unwrap_err();
    assert!(err.to_string().contains("UTF-16"), "{err}");
    assert!(place.log("glab").iter().all(|e| e["key"] != "glab.mr-create"));

    let az = place.program("az");
    place.answer("az.repos-pr-list", "[]");
    let ado = place.client("https://dev.azure.com/org/proj/_git/repo", Tools { az: Some(az), ..Tools::default() });
    let err = ado
        .create(&CreateOptions { head: "feat".into(), title: "t".repeat(31_600), body: "ok".into(), ..CreateOptions::default() })
        .unwrap_err();
    assert!(err.to_string().contains("UTF-16"), "{err}");
    assert!(place.log("az").iter().all(|e| e["key"] != "az.repos-pr-create"));
}

#[test]
fn protected_branch_filters_non_protection_and_quotes_suggestions() {
    for not_protected in [
        " ! [remote rejected] main -> main (GH007: Your push would publish a private email address.)",
        " ! [remote rejected] main -> main (refusing to allow a Personal Access Token to create or update workflow `.github/workflows/ci.yml` without `workflow` scope)",
        " ! [remote rejected] main -> main (large files detected)",
        " ! [remote rejected] main -> main (LFS error uploading object)",
        " ! [remote rejected] main -> main (shallow update not allowed)",
        " ! [remote rejected] main -> main (custom rejection)",
    ] {
        assert!(!pr::is_protected_branch_push_error(not_protected), "should not be protected: {not_protected}");
    }
    assert!(pr::is_protected_branch_push_error(" ! [remote rejected] main -> main (pre-receive hook declined)"));
    assert!(pr::is_protected_branch_push_error("remote: error: GH006: Protected branch update failed for refs/heads/workflow-fix."));

    let same = pr::protected_branch_suggestion("origin", "refs/heads/main", "main");
    assert!(same.message.contains("Create a branch first"), "{}", same.message);
    assert!(!same.commands.iter().any(|c| c.contains("--head main --base main")));

    let spaced = pr::protected_branch_suggestion("my remote", "refs/heads/release branch", "feat$1");
    assert_eq!(
        spaced.commands,
        [
            "git push -u 'my remote' 'feat$1'",
            "entomatica pr create --head 'feat$1' --base 'release branch'"
        ]
    );
}

#[test]
fn preview_rejects_flag_base_and_max_chars_errors_on_typos() {
    let place = Place::new();
    let client = place.client("https://github.com/example/widgets", Tools::default());
    let err = client.preview(Some("feat"), Some("--all")).unwrap_err();
    assert!(err.to_string().contains("cannot start with -"), "{err}");

    let err = pr::run_pr(place.path(), &["show".into(), "1".into(), "--max-chars".into(), "5k".into()]).unwrap_err();
    assert!(err.to_string().contains("--max-chars"), "{err}");
    let err = pr::run_issues(place.path(), &["show".into(), "1".into(), "--max-chars".into(), "0".into()]).unwrap_err();
    assert!(err.to_string().contains("--max-chars"), "{err}");
}

// gh and glab choose a repository by themselves where there are several remotes. One that was named
// is the one that is asked.
#[test]
fn the_remote_that_was_named_is_the_one_asked() {
    let place = Place::new();
    let (gh, glab) = (place.program("gh"), place.program("glab"));
    place.answer("gh.pr-list", "[]");
    place.answer("glab.mr-list", "[]");
    let of = |url: &str, remote: &str| {
        let repo = pr::parse_remote_url(url, None, remote).unwrap();
        Client::new(place.path(), repo, Tools { gh: Some(gh.clone()), glab: Some(glab.clone()), ..Tools::default() }).list(&ListOptions::default()).unwrap();
    };
    of("https://github.com/example/widgets.git", "origin");
    of("https://github.com/upstream/widgets.git", "upstream");
    of("https://gitlab.com/group/tool.git", "upstream");
    assert!(!args_of(&place.log("gh")[0]).iter().any(|a| a.starts_with("--repo")));
    assert!(args_of(&place.log("gh")[1]).contains(&"--repo=github.com/upstream/widgets".to_owned()));
    assert!(args_of(&place.log("glab")[0]).contains(&"--repo=https://gitlab.com/group/tool".to_owned()));
}
