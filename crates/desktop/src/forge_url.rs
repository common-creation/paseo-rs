//! Web addresses of a workspace's branch or file on its git host (upstream `git/forge-url.ts`
//! and `forge-manifest.ts`). A self-hosted instance keeps the host, port and scheme of its
//! remote; an unknown forge has no address. Also the issues and change requests that prose names
//! like `#12` (upstream `git/forge-shorthand`), and those whose address a prompt has (upstream
//! `git/forge-refs`).

use std::ops::Range;

use paseo_core::git_remote::{normalize_host, parse_git_remote_location};
use paseo_protocol::ForgeSearchItemKind;
use rune_kit::TextLink;

struct Forge {
    id: &'static str,
    label: &'static str,
    /// The web host first, then its aliases.
    cloud_hosts: &'static [&'static str],
    tree: &'static str,
    blob: &'static str,
    /// What precedes the last line in a line anchor.
    line_end: &'static str,
    /// The marks of a number in prose, each with the path of what it names.
    references: &'static [(char, &'static str)],
    /// The path of a change request.
    change_requests: &'static str,
    /// What follows the address of a change request in that of its checks.
    checks: Option<&'static str>,
}

const fn gitea(id: &'static str, label: &'static str, hosts: &'static [&'static str]) -> Forge {
    Forge {
        id,
        label,
        cloud_hosts: hosts,
        tree: "/src/branch/",
        blob: "/src/branch/",
        line_end: "-L",
        references: &[('!', "/pulls/"), ('#', "/issues/")],
        change_requests: "/pulls/",
        checks: None,
    }
}

const FORGES: &[Forge] = &[
    Forge {
        id: "github",
        label: "GitHub",
        cloud_hosts: &["github.com", "ssh.github.com"],
        tree: "/tree/",
        blob: "/blob/",
        line_end: "-L",
        // GitHub sends the number of a pull request on to it.
        references: &[('#', "/issues/")],
        change_requests: "/pull/",
        checks: Some("/checks"),
    },
    Forge {
        id: "gitlab",
        label: "GitLab",
        cloud_hosts: &["gitlab.com"],
        tree: "/-/tree/",
        blob: "/-/blob/",
        line_end: "-",
        references: &[('!', "/-/merge_requests/"), ('#', "/-/issues/")],
        change_requests: "/-/merge_requests/",
        checks: Some("/pipelines"),
    },
    gitea("gitea", "Gitea", &["gitea.com"]),
    gitea("forgejo", "Forgejo", &[]),
    gitea("codeberg", "Codeberg", &["codeberg.org"]),
];

pub(crate) struct Remote<'a> {
    /// The forge the host resolved, when it did.
    pub forge: Option<&'a str>,
    /// The web host it resolved (`forgeWeb.host`).
    pub web_host: Option<&'a str>,
    /// The repository that owns the numbers, when it is not this one: the parent of a fork.
    pub reference_repository: Option<&'a str>,
    pub url: &'a str,
}

/// `encodeURIComponent` of each `/`-separated part.
fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The forge of a remote, its web origin and the path of the repository.
fn locate(checkout: &Remote<'_>) -> Option<(&'static Forge, String, String)> {
    let remote = parse_git_remote_location(checkout.url)?;
    if remote.path.split('/').any(|part| part == "..") {
        return None;
    }
    let forge = match checkout.forge.filter(|id| !id.is_empty()) {
        Some(id) => FORGES.iter().find(|forge| forge.id == id)?,
        None => FORGES
            .iter()
            .find(|forge| forge.cloud_hosts.contains(&remote.host.as_str()))?,
    };
    let cloud = forge.cloud_hosts.contains(&remote.host.as_str());
    let host = match checkout.web_host {
        Some(host) => host,
        None if cloud => forge.cloud_hosts[0],
        None => &remote.host,
    };
    // The web UI shares only an http(s) origin's port, never an SSH one.
    let web_origin = !cloud && matches!(remote.transport, "http" | "https");
    let scheme = if web_origin {
        remote.transport
    } else {
        "https"
    };
    let port = remote
        .port
        .filter(|_| web_origin)
        .map(|port| format!(":{port}"))
        .unwrap_or_default();
    Some((
        forge,
        format!("{scheme}://{host}{port}"),
        remote.path.clone(),
    ))
}

/// The address of a change request's checks (upstream `buildForgeChecksUrl`), on a forge that has
/// one. Without a `forge` the address itself tells.
pub(crate) fn checks(forge: Option<&str>, change_request: &str) -> Option<String> {
    let suffix = match forge.filter(|id| !id.is_empty()) {
        Some(id) => FORGES.iter().find(|forge| forge.id == id),
        None => FORGES
            .iter()
            .find(|forge| change_request.contains(forge.change_requests)),
    }?
    .checks?;
    let mut url = url::Url::parse(change_request).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let path = url.path();
    let path = format!("{}{suffix}", path.strip_suffix('/').unwrap_or(path));
    url.set_path(&path);
    Some(url.into())
}

/// The forge's id and name, and the address of the branch, or of `file` (relative to the
/// repository) at its lines.
pub(crate) fn target(
    checkout: &Remote<'_>,
    branch: &str,
    file: Option<(&str, Option<(u64, u64)>)>,
) -> Option<(&'static str, &'static str, String)> {
    let (forge, origin, repository) = locate(checkout)?;
    let branch = branch.trim();
    if branch.is_empty() || branch == "HEAD" {
        return None;
    }
    let mut url = format!("{origin}/{repository}");
    match file {
        Some((path, lines)) => {
            url.push_str(&format!(
                "{}{}/{}",
                forge.blob,
                encode_path(branch),
                encode_path(path)
            ));
            if let Some((start, end)) = lines.filter(|(start, _)| *start > 0) {
                url.push_str(&format!("#L{start}"));
                if end > start {
                    url.push_str(&format!("{}{end}", forge.line_end));
                }
            }
        }
        None => url.push_str(&format!("{}{}", forge.tree, encode_path(branch))),
    }
    Some((forge.id, forge.label, url))
}

/// Finds the numbers of issues and change requests in prose, such as `#12`, `!12` or
/// `owner/repo#12`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct References {
    origin: String,
    repository: String,
    marks: &'static [(char, &'static str)],
}

pub(crate) fn references(checkout: &Remote<'_>) -> Option<References> {
    let (forge, origin, repository) = locate(checkout)?;
    let owner = checkout.reference_repository.map(str::to_owned);
    Some(References {
        origin,
        repository: owner.unwrap_or(repository),
        marks: forge.references,
    })
}

impl References {
    /// Whether `text` refers to `url` by its number.
    pub(crate) fn names(&self, text: &str, url: &str) -> bool {
        let mut found = text.match_indices(['#', '!']);
        found.any(|(at, mark)| {
            self.link(text, at, mark)
                .is_some_and(|(_, named)| named == url)
        })
    }

    pub(crate) fn links(&self, run: &str) -> Vec<TextLink> {
        let found = run.match_indices(['#', '!']);
        found
            .filter_map(|(at, mark)| {
                let (range, url) = self.link(run, at, mark)?;
                Some(TextLink::new(range, url))
            })
            .collect()
    }

    fn link(&self, run: &str, at: usize, mark: &str) -> Option<(Range<usize>, String)> {
        let (_, infix) = self.marks.iter().find(|(own, _)| mark.starts_with(*own))?;
        let rest = &run[at + 1..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        let number = &rest[..digits];
        let next = rest.as_bytes().get(digits);
        if !(1..=9).contains(&digits)
            || number.starts_with('0')
            || next.is_some_and(|next| next.is_ascii_alphanumeric() || *next == b'_')
        {
            return None;
        }
        let in_path = |byte: u8| byte.is_ascii_alphanumeric() || b"_.-/".contains(&byte);
        let before = run.as_bytes()[..at].iter();
        let start = at - before.rev().take_while(|byte| in_path(**byte)).count();
        // A reference never continues a word, a path, the fragment of an address or an entity.
        if start > 0 && b"@#!&".contains(&run.as_bytes()[start - 1]) {
            return None;
        }
        let named = &run[start..at];
        let parts = || named.split('/');
        let repository = match named {
            "" => &self.repository,
            _ if parts().count() > 1 && parts().all(|part| !part.is_empty() && part != "..") => {
                named
            }
            _ => return None,
        };
        let url = format!("{}/{repository}{infix}{number}", self.origin);
        Some((start..at + 1 + digits, url))
    }
}

/// An issue or a change request of the repository at hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ForgeRef {
    pub change_request: bool,
    pub number: u64,
}

impl ForgeRef {
    pub(crate) fn new(kind: ForgeSearchItemKind, number: u64) -> Self {
        Self {
            change_request: kind == ForgeSearchItemKind::ChangeRequest,
            number,
        }
    }
}

/// The web addresses in `text`, without the punctuation of the sentence around them.
fn web_urls(text: &str) -> impl Iterator<Item = &str> {
    let mut from = 0;
    text.match_indices("://").filter_map(move |(at, mark)| {
        let before = &text.as_bytes()[from.min(at)..at];
        let ends = |scheme: &str| {
            let start = before.len().checked_sub(scheme.len());
            start.is_some_and(|start| before[start..].eq_ignore_ascii_case(scheme.as_bytes()))
        };
        let scheme = ["https", "http"].into_iter().find(|scheme| ends(scheme))?;
        let rest = &text[at + mark.len()..];
        let stops = |c: char| c.is_whitespace() || "<>\"'`)]".contains(c);
        let length = rest.find(stops).unwrap_or(rest.len());
        from = at + mark.len() + length;
        let url = &text[at - scheme.len()..from];
        (length > 0).then(|| url.trim_end_matches(['.', ',', ';', ':', '!']))
    })
}

/// Whether `text` has an address that looks like the one of an issue or a change request, of any
/// repository.
pub(crate) fn may_link(text: &str) -> bool {
    let kinds = || {
        let issues = FORGES.iter().flat_map(|forge| forge.references);
        let issues = issues.map(|(_, infix)| *infix);
        issues.chain(FORGES.iter().map(|forge| forge.change_requests))
    };
    web_urls(text).any(|url| {
        kinds().any(|infix| {
            url.split_once(infix)
                .is_some_and(|(_, rest)| rest.starts_with(|c: char| c.is_ascii_digit()))
        })
    })
}

/// The issues and change requests of the repository at `remote_url` whose address is in `text`,
/// in its order.
pub(crate) fn linked(text: &str, remote_url: &str) -> Vec<ForgeRef> {
    let mut found = Vec::new();
    let Some(remote) = parse_git_remote_location(remote_url) else {
        return found;
    };
    let own = |forge: &&Forge| forge.cloud_hosts.contains(&remote.host.as_str());
    // Any forge may be at a host that none of them is known by.
    let known = FORGES.iter().any(|forge| own(&forge));
    let forges: Vec<_> = FORGES.iter().filter(|f| !known || own(f)).collect();
    let is_host = |host: &str| {
        let host = normalize_host(host);
        host == remote.host
            || (known
                && forges
                    .iter()
                    .any(|f| f.cloud_hosts.contains(&host.as_str())))
    };
    for url in web_urls(text) {
        let Ok(url) = url::Url::parse(url) else {
            continue;
        };
        if !url.host_str().is_some_and(is_host) {
            continue;
        }
        let Some(path) = crate::file_links::percent_decoded(url.path()) else {
            continue;
        };
        let reference = forges.iter().find_map(|forge| {
            let issues = forge.references.iter().find(|(mark, _)| *mark == '#');
            let infixes = [
                (true, Some(forge.change_requests)),
                (false, issues.map(|i| i.1)),
            ];
            infixes.into_iter().find_map(|(change_request, infix)| {
                let number = path_number(&path, &format!("/{}{}", remote.path, infix?))?;
                Some(ForgeRef {
                    change_request,
                    number,
                })
            })
        });
        if let Some(reference) = reference
            && !found.contains(&reference)
        {
            found.push(reference);
        }
    }
    found
}

/// The number that follows `prefix` in `path`, as a part of its own.
fn path_number(path: &str, prefix: &str) -> Option<u64> {
    let start = path.get(..prefix.len())?;
    if start.to_lowercase() != prefix.to_lowercase() {
        return None;
    }
    let number = path[prefix.len()..].split('/').next()?;
    if !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    // JavaScript's largest safe integer.
    number.parse().ok().filter(|n| (1..1 << 53).contains(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(
        forge: Option<&str>,
        web_host: Option<&str>,
        remote_url: &str,
        file: Option<(&str, Option<(u64, u64)>)>,
    ) -> Option<String> {
        let checkout = Remote {
            forge,
            web_host,
            reference_repository: None,
            url: remote_url,
        };
        target(&checkout, "feat/a#b", file).map(|(_, _, url)| url)
    }

    #[test]
    fn checks_have_an_address_where_the_forge_gives_them_one() {
        for (forge, url, expected) in [
            (
                Some("github"),
                "https://github.com/acme/repo/pull/12/",
                Some("https://github.com/acme/repo/pull/12/checks"),
            ),
            (
                None,
                "https://github.com/acme/repo/pull/12?w=1",
                Some("https://github.com/acme/repo/pull/12/checks?w=1"),
            ),
            (
                Some("gitlab"),
                "https://gitlab.com/acme/repo/-/merge_requests/12",
                Some("https://gitlab.com/acme/repo/-/merge_requests/12/pipelines"),
            ),
            (
                Some("codeberg"),
                "https://codeberg.org/acme/repo/pulls/12",
                None,
            ),
            (
                Some("bitbucket"),
                "https://bitbucket.org/acme/repo/pull-requests/12",
                None,
            ),
            (Some("gitlab"), "not a url", None),
        ] {
            assert_eq!(checks(forge, url).as_deref(), expected, "{url}");
        }
    }

    #[test]
    fn numbers_in_prose_name_issues_and_change_requests() {
        let find = |forge, url, reference_repository, text: &str| {
            let found = references(&Remote {
                forge,
                web_host: None,
                reference_repository,
                url,
            });
            let marks = found.into_iter().flat_map(|own| {
                let ends = text.match_indices(['#', '!']);
                ends.filter_map(|(at, mark)| own.link(text, at, mark))
                    .map(|(range, url)| (text[range].to_owned(), url))
                    .collect::<Vec<_>>()
            });
            marks.collect::<Vec<_>>()
        };
        let own = |text: &str, url: &str| (text.to_owned(), url.to_owned());
        let github = "git@github.com:o/r.git";
        let text =
            "#880 の続き (#1), #2. a/b#3, foo#4 #5abc &#6; x/#7 #0 #08 wow!9 !9 u@h#10 日#11";
        assert_eq!(
            find(None, github, None, text),
            [
                own("#880", "https://github.com/o/r/issues/880"),
                own("#1", "https://github.com/o/r/issues/1"),
                own("#2", "https://github.com/o/r/issues/2"),
                own("a/b#3", "https://github.com/a/b/issues/3"),
                own("#11", "https://github.com/o/r/issues/11"),
            ]
        );
        assert_eq!(
            find(None, github, Some("parent/r"), "#1 a/b#2"),
            [
                own("#1", "https://github.com/parent/r/issues/1"),
                own("a/b#2", "https://github.com/a/b/issues/2"),
            ]
        );
        let gitlab = "https://gitlab.com/g/p.git";
        assert_eq!(
            find(None, gitlab, None, "!7 g/sub/q#3"),
            [
                own("!7", "https://gitlab.com/g/p/-/merge_requests/7"),
                own("g/sub/q#3", "https://gitlab.com/g/sub/q/-/issues/3"),
            ]
        );
        assert!(find(None, "git@git.corp:a/b.git", None, "#1").is_empty());
    }

    #[test]
    fn addresses_in_a_prompt_name_the_repositorys_issues_and_change_requests() {
        let refs = |text: &str, remote: &str| {
            let found = linked(text, remote).into_iter();
            found
                .map(|own| (own.change_request, own.number))
                .collect::<Vec<_>>()
        };
        for (remote, text, expected) in [
            (
                "git@github.com:getpaseo/paseo.git",
                "https://github.com/getpaseo/paseo/pull/994/files?diff=split#discussion_r123",
                (true, 994),
            ),
            (
                "ssh://git@ssh.github.com/getpaseo/paseo.git",
                "HTTPS://GitHub.com/GetPaseo/paseo/issues/456",
                (false, 456),
            ),
            (
                "git@gitlab.com:group/subgroup/project.git",
                "https://gitlab.com/group/subgroup/project/-/merge_requests/73/diffs",
                (true, 73),
            ),
            (
                "ssh://git@git.example.com/acme/project.git",
                "https://git.example.com/acme/project/pulls/31/files",
                (true, 31),
            ),
            (
                "git@codeberg.org:acme/project.git",
                "https://codeberg.org/acme/project/issues/8",
                (false, 8),
            ),
        ] {
            assert_eq!(refs(text, remote), [expected], "{text}");
        }
        let gitlab = "git@gitlab.com:group/project.git";
        for text in [
            "https://other.example/group/project/-/merge_requests/1",
            "https://gitlab.com/group/other/-/merge_requests/1",
            "https://gitlab.com/group/project/-/merge_requests/1oops",
            "https://gitlab.com/group/project/-/merge_requests/0",
            // The path of another forge.
            "https://gitlab.com/group/project/pull/31",
            "ftp://gitlab.com/group/project/-/issues/1",
        ] {
            assert!(refs(text, gitlab).is_empty(), "{text}");
        }
        let text = "[MR](https://gitlab.com/group/project/-/merge_requests/12/diffs).\n\
                    https://gitlab.com/group/project/-/issues/34#note_1,\n\
                    https://gitlab.com/group/project/-/merge_requests/12。\n\
                    前https://gitlab.com/group/project/-/issues/99!";
        assert_eq!(refs(text, gitlab), [(true, 12), (false, 34), (false, 99)]);
        assert!(refs(text, "").is_empty());
        assert!(may_link(text) && may_link("see https://github.com/o/r/pull/7"));
        assert!(!may_link(
            "https://example.com/docs https://github.com/o/r/pulls"
        ));
    }

    #[test]
    fn addresses_follow_each_forges_grammar() {
        let github = "git@github.com:org/repo.git";
        assert_eq!(
            url(None, None, github, None).as_deref(),
            Some("https://github.com/org/repo/tree/feat/a%23b")
        );
        assert_eq!(
            url(None, None, github, Some(("src/a b.rs", Some((3, 7))))).as_deref(),
            Some("https://github.com/org/repo/blob/feat/a%23b/src/a%20b.rs#L3-L7")
        );
        let nested = "https://gitlab.com/group/sub/repo.git";
        assert_eq!(
            url(None, None, nested, Some(("a.rs", Some((3, 7))))).as_deref(),
            Some("https://gitlab.com/group/sub/repo/-/blob/feat/a%23b/a.rs#L3-7")
        );
        assert_eq!(
            url(Some("codeberg"), None, "https://codeberg.org/o/r", None).as_deref(),
            Some("https://codeberg.org/o/r/src/branch/feat/a%23b")
        );
    }

    #[test]
    fn hosts_come_from_the_remote_or_the_daemon() {
        // SSH aliases and ports never reach the web address.
        assert_eq!(
            url(None, None, "ssh://git@ssh.github.com:443/o/r.git", None).as_deref(),
            Some("https://github.com/o/r/tree/feat/a%23b")
        );
        assert_eq!(
            url(Some("github"), Some("github.com"), "git@work:o/r.git", None).as_deref(),
            Some("https://github.com/o/r/tree/feat/a%23b")
        );
        // A self-hosted web origin keeps its scheme and port.
        assert_eq!(
            url(Some("gitea"), None, "http://git.local:3000/o/r.git", None).as_deref(),
            Some("http://git.local:3000/o/r/src/branch/feat/a%23b")
        );
        // Unknown hosts and forges have no address.
        assert_eq!(url(None, None, "https://git.local/o/r.git", None), None);
        assert_eq!(
            url(Some("other"), None, "https://git.local/o/r.git", None),
            None
        );
        assert_eq!(url(None, None, "/srv/repo.git", None), None);
    }
}
