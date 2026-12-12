//! The git branch a folder is on, read from the repository's files. No git
//! command is run, and a folder outside any repository has no branch.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf, Prefix};

/// How far up from the folder a repository is looked for.
const MAX_PARENTS: usize = 32;
/// `HEAD` and a worktree's `.git` file are a line each; anything much larger
/// is not one of them.
const MAX_BYTES: u64 = 4096;
/// Characters of a commit id shown when no branch is checked out.
const SHORT_ID: usize = 7;

/// The branch checked out in the repository `cwd` is in, or the short commit
/// id when none is. `None` outside a repository, or when it cannot be read.
pub fn branch(cwd: &str) -> Option<String> {
    if cwd.is_empty() {
        return None;
    }
    let head = Path::new(cwd)
        .ancestors()
        .take(MAX_PARENTS)
        .find_map(head_file)?;
    parse_head(&read_small(&head)?)
}

/// The `HEAD` file of the repository whose top folder is `dir`, if it is one.
fn head_file(dir: &Path) -> Option<PathBuf> {
    let dot_git = dir.join(".git");
    // Not followed if it is a link: opening it to look would be too late.
    let kind = fs::symlink_metadata(&dot_git).ok()?.file_type();
    let head = if kind.is_dir() {
        dot_git.join("HEAD")
    } else if kind.is_file() {
        // A worktree or a submodule: `.git` is a file naming the real folder.
        let text = read_small(&dot_git)?;
        let target = text.lines().next()?.strip_prefix("gitdir:")?.trim();
        lexical(&dir.join(target).join("HEAD"))
    } else {
        return None;
    };
    (stays_local(&head, dir) && no_links(&head, dir)).then_some(head)
}

/// `path` with its `.` and `..` parts worked out by name alone, so that what
/// is checked below is what gets opened.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// Whether no part of `path` is a symbolic link or a junction, the folders
/// above `dir` aside: the session already runs under those. A link in the
/// repository could lead to a network share as well as a `.git` file can,
/// and following it to see where it goes is the very thing to avoid.
fn no_links(path: &Path, dir: &Path) -> bool {
    let mut parts: Vec<&Path> = path.ancestors().collect();
    parts.reverse();
    parts
        .into_iter()
        .filter(|part| !dir.starts_with(part))
        .all(|part| fs::symlink_metadata(part).is_ok_and(|meta| !meta.file_type().is_symlink()))
}

/// Whether reading `path` reaches no machine that reading `dir` does not.
/// The `.git` file comes with the repository, which may be someone else's:
/// one naming a network share would have Windows sign in to that server
/// just because a session was started in the folder.
fn stays_local(path: &Path, dir: &Path) -> bool {
    match (prefix(path), prefix(dir)) {
        (None | Some(Prefix::Disk(_) | Prefix::VerbatimDisk(_)), _) => true,
        (there, here) => there == here,
    }
}

fn prefix(path: &Path) -> Option<Prefix<'_>> {
    match path.components().next() {
        Some(Component::Prefix(p)) => Some(p.kind()),
        _ => None,
    }
}

/// The text of a file no longer than `MAX_BYTES`. Only a regular file is
/// read, and never past the limit, whatever its size is said to be.
fn read_small(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// What a `HEAD` file says: `ref: refs/heads/<branch>`, or a commit id.
fn parse_head(text: &str) -> Option<String> {
    let line = text.lines().next()?.trim();
    let name: String = match line.strip_prefix("ref:") {
        Some(reference) => {
            let reference = reference.trim();
            reference.strip_prefix("refs/heads/").unwrap_or(reference)
        }
        None if line.len() >= SHORT_ID && line.chars().all(|c| c.is_ascii_hexdigit()) => {
            &line[..SHORT_ID]
        }
        None => return None,
    }
    .chars()
    .filter(|c| !c.is_control())
    .collect();
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of its own under the system's temporary folder, removed when
    /// the test ends.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("bellpanel-git-{name}-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }

        fn write(&self, path: &str, text: &str) {
            let file = self.0.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }

        fn branch(&self, folder: &str) -> Option<String> {
            branch(self.0.join(folder).to_str().unwrap())
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_folder_outside_any_repository_has_no_branch() {
        let s = Scratch::new("none");
        s.write("notes/readme.txt", "");
        // The folders above the scratch one are not ours to judge, so only
        // the parsing of what is found is checked there.
        assert_eq!(head_file(&s.0.join("notes")), None);
        assert_eq!(branch(""), None);
    }

    #[test]
    fn a_subfolder_is_on_its_repositorys_branch() {
        let s = Scratch::new("sub");
        s.write("repo/.git/HEAD", "ref: refs/heads/feat/rows\n");
        s.write("repo/src/deep/file.txt", "");
        assert_eq!(s.branch("repo").as_deref(), Some("feat/rows"));
        assert_eq!(s.branch("repo/src/deep").as_deref(), Some("feat/rows"));
    }

    #[test]
    fn a_worktree_is_on_its_own_branch() {
        let s = Scratch::new("worktree");
        s.write("repo/.git/HEAD", "ref: refs/heads/main\n");
        s.write("repo/.git/worktrees/fix/HEAD", "ref: refs/heads/fix\n");
        s.write("tree/.git", "gitdir: ../repo/.git/worktrees/fix\n");
        assert_eq!(s.branch("tree").as_deref(), Some("fix"));
        assert_eq!(s.branch("repo").as_deref(), Some("main"));
    }

    #[test]
    fn a_file_over_the_limit_is_not_read() {
        let s = Scratch::new("large");
        s.write("repo/.git/HEAD", &"x".repeat(MAX_BYTES as usize + 1));
        assert_eq!(s.branch("repo"), None);
        assert_eq!(read_small(&s.0.join("repo")), None, "a folder is no file");
    }

    #[cfg(windows)]
    #[test]
    fn a_git_file_naming_a_network_share_is_not_followed() {
        let s = Scratch::new("share");
        for target in [
            r"\\server\share\repo.git",
            "//server/share/repo.git",
            r"\\?\UNC\server\share\repo.git",
            r"\\.\pipe\name",
        ] {
            s.write("tree/.git", &format!("gitdir: {target}\n"));
            assert_eq!(head_file(&s.0.join("tree")), None, "{target}");
        }
        // A worktree's `.git` names its folder by an absolute path on a drive.
        let real = s.0.join("repo/.git/worktrees/fix");
        s.write("repo/.git/worktrees/fix/HEAD", "ref: refs/heads/fix\n");
        s.write("tree/.git", &format!("gitdir: {}\n", real.display()));
        assert_eq!(s.branch("tree").as_deref(), Some("fix"));
    }

    #[cfg(windows)]
    #[test]
    fn a_link_on_the_way_to_head_is_not_followed() {
        let s = Scratch::new("link");
        s.write("real/gitdir/HEAD", "ref: refs/heads/fix\n");
        s.write("tree/keep.txt", "");
        s.write("repo/keep.txt", "");
        // A junction needs no privilege to make, and is a link all the same.
        let junction = |from: &str, to: &str| {
            // `cmd` reads a forward slash as the start of a switch.
            let path = |name: &str| name.split('/').fold(s.0.clone(), |p, part| p.join(part));
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(path(from))
                .arg(path(to))
                .output()
                .unwrap();
            assert!(made.status.success(), "{made:?}");
        };
        // Named by a `.git` file, through a link inside the repository.
        junction("tree/link", "real");
        s.write("tree/.git", "gitdir: link/gitdir\n");
        assert_eq!(head_file(&s.0.join("tree")), None);
        // The `.git` folder itself is a link.
        junction("repo/.git", "real/gitdir");
        assert_eq!(head_file(&s.0.join("repo")), None);
        // The same files without a link are read.
        s.write("plain/.git", "gitdir: ../real/./gitdir/../gitdir\n");
        assert_eq!(s.branch("plain").as_deref(), Some("fix"));
        // The `.git` file itself is a link to that one: it is not opened.
        // Making a file link needs a privilege, so this part runs only
        // where the system allows it.
        s.write("linked/keep.txt", "");
        let link = s.0.join("linked").join(".git");
        if std::os::windows::fs::symlink_file(s.0.join("plain").join(".git"), &link).is_ok() {
            assert_eq!(head_file(&s.0.join("linked")), None);
        }
    }

    #[test]
    fn a_detached_head_shows_the_short_commit_id() {
        assert_eq!(
            parse_head("0123456789abcdef0123456789abcdef01234567\n").as_deref(),
            Some("0123456")
        );
    }

    #[test]
    fn a_head_that_is_neither_is_left_out() {
        assert_eq!(parse_head(""), None);
        assert_eq!(parse_head("not a head\n"), None);
        assert_eq!(parse_head("ref: \n"), None);
    }
}
