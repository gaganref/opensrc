use std::fs;
use std::path::Path;
use std::process::Command;

use super::cache::{get_repo_display_name, get_repo_path, get_repo_relative_path};
use super::error::{Error, Result};
use super::registries::repo::{is_commit_hash_ref, ResolvedRepo};
use super::registries::{authenticated_clone_url, Registry, ResolvedPackage};

#[derive(Debug)]
pub struct FetchResult {
    pub package: String,
    pub version: String,
    pub path: String,
    pub success: bool,
    pub error: Option<String>,
    pub registry: Option<Registry>,
}

struct CloneResult {
    success: bool,
    error: Option<String>,
}

fn git_clone_output(args: &[&str]) -> std::io::Result<std::process::Output> {
    Command::new("git")
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
}

fn git_output(args: &[&str]) -> std::io::Result<std::process::Output> {
    Command::new("git")
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
}

fn stderr_string(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).trim().to_string()
}

fn clone_at_tag(repo_url: &str, target: &Path, version: &str) -> CloneResult {
    let tags = [format!("v{version}"), version.to_string()];
    let target_str = target.to_string_lossy();

    for tag in &tags {
        let output = git_clone_output(&[
            "clone",
            "--depth",
            "1",
            "--branch",
            tag,
            "--single-branch",
            repo_url,
            &target_str,
        ]);

        match output {
            Ok(o) if o.status.success() => {
                return CloneResult {
                    success: true,
                    error: None,
                }
            }
            _ => {
                let _ = fs::remove_dir_all(target);
                continue;
            }
        }
    }

    let output = git_clone_output(&["clone", "--depth", "1", repo_url, &target_str]);

    match output {
        Ok(o) if o.status.success() => CloneResult {
            success: true,
            error: Some(format!(
                "Could not find tag for version {version}, cloned default branch instead"
            )),
        },
        Ok(o) => {
            let stderr = stderr_string(&o);
            let msg = if stderr.is_empty() {
                "Failed to clone repository".to_string()
            } else {
                format!("Failed to clone repository: {stderr}")
            };
            CloneResult {
                success: false,
                error: Some(msg),
            }
        }
        Err(e) => CloneResult {
            success: false,
            error: Some(format!("Failed to run git: {e}")),
        },
    }
}

fn clone_at_ref(repo_url: &str, target: &Path, git_ref: &str) -> CloneResult {
    let target_str = target.to_string_lossy();

    if is_commit_hash_ref(git_ref) {
        return clone_at_commit(repo_url, target, git_ref);
    }

    let output = git_clone_output(&[
        "clone",
        "--depth",
        "1",
        "--branch",
        git_ref,
        "--single-branch",
        repo_url,
        &target_str,
    ]);

    if let Ok(o) = output {
        if o.status.success() {
            return CloneResult {
                success: true,
                error: None,
            };
        }

        let stderr = stderr_string(&o);
        let msg = if stderr.is_empty() {
            format!("Failed to fetch explicit ref \"{git_ref}\"")
        } else {
            format!("Failed to fetch explicit ref \"{git_ref}\": {stderr}")
        };
        let _ = fs::remove_dir_all(target);
        return CloneResult {
            success: false,
            error: Some(msg),
        };
    }

    let _ = fs::remove_dir_all(target);

    CloneResult {
        success: false,
        error: Some("Failed to run git".to_string()),
    }
}

fn clone_at_commit(repo_url: &str, target: &Path, git_ref: &str) -> CloneResult {
    let target_str = target.to_string_lossy();

    let init = git_output(&["init", &target_str]);
    if let Err(e) = init {
        return CloneResult {
            success: false,
            error: Some(format!("Failed to run git: {e}")),
        };
    }
    if let Ok(o) = init {
        if !o.status.success() {
            let stderr = stderr_string(&o);
            return CloneResult {
                success: false,
                error: Some(format!("Failed to initialize repository: {stderr}")),
            };
        }
    }

    let target_str = target.to_string_lossy();
    let remote = git_output(&["-C", &target_str, "remote", "add", "origin", repo_url]);
    match remote {
        Ok(o) if o.status.success() => {}
        Ok(o) => {
            let stderr = stderr_string(&o);
            let _ = fs::remove_dir_all(target);
            return CloneResult {
                success: false,
                error: Some(format!("Failed to configure repository remote: {stderr}")),
            };
        }
        Err(e) => {
            let _ = fs::remove_dir_all(target);
            return CloneResult {
                success: false,
                error: Some(format!("Failed to run git: {e}")),
            };
        }
    }

    let fetch = git_output(&[
        "-C",
        &target_str,
        "fetch",
        "--depth",
        "1",
        "origin",
        git_ref,
    ]);
    let mut checkout_ref = "FETCH_HEAD".to_string();
    match fetch {
        Ok(o) if o.status.success() => {}
        Ok(o) => {
            let stderr = stderr_string(&o);
            if git_ref.len() < 40 {
                match git_output(&["-C", &target_str, "fetch", "origin"]) {
                    Ok(fallback) if fallback.status.success() => {
                        checkout_ref = git_ref.to_string();
                    }
                    Ok(fallback) => {
                        let fallback_stderr = stderr_string(&fallback);
                        let _ = fs::remove_dir_all(target);
                        let msg = if stderr.is_empty() && fallback_stderr.is_empty() {
                            format!("Failed to fetch explicit commit \"{git_ref}\"")
                        } else {
                            format!(
                                "Failed to fetch explicit commit \"{git_ref}\": {stderr} {fallback_stderr}"
                            )
                        };
                        return CloneResult {
                            success: false,
                            error: Some(msg.trim().to_string()),
                        };
                    }
                    Err(e) => {
                        let _ = fs::remove_dir_all(target);
                        return CloneResult {
                            success: false,
                            error: Some(format!("Failed to run git: {e}")),
                        };
                    }
                }
            } else {
                let _ = fs::remove_dir_all(target);
                let msg = if stderr.is_empty() {
                    format!("Failed to fetch explicit commit \"{git_ref}\"")
                } else {
                    format!("Failed to fetch explicit commit \"{git_ref}\": {stderr}")
                };
                return CloneResult {
                    success: false,
                    error: Some(msg),
                };
            }
        }
        Err(e) => {
            let _ = fs::remove_dir_all(target);
            return CloneResult {
                success: false,
                error: Some(format!("Failed to run git: {e}")),
            };
        }
    }

    let checkout = git_output(&["-C", &target_str, "checkout", "--detach", &checkout_ref]);
    match checkout {
        Ok(o) if o.status.success() => CloneResult {
            success: true,
            error: None,
        },
        Ok(o) => {
            let stderr = stderr_string(&o);
            let _ = fs::remove_dir_all(target);
            let msg = if stderr.is_empty() {
                format!("Failed to checkout explicit commit \"{git_ref}\"")
            } else {
                format!("Failed to checkout explicit commit \"{git_ref}\": {stderr}")
            };
            CloneResult {
                success: false,
                error: Some(msg),
            }
        }
        Err(e) => {
            let _ = fs::remove_dir_all(target);
            CloneResult {
                success: false,
                error: Some(format!("Failed to run git: {e}")),
            }
        }
    }
}

fn remove_git_dir(repo_path: &Path) {
    let git_dir = repo_path.join(".git");
    if git_dir.exists() {
        let _ = fs::remove_dir_all(&git_dir);
    }
}

pub fn fetch_source(resolved: &ResolvedPackage) -> Result<FetchResult> {
    let display_name = get_repo_display_name(&resolved.repo_url).ok_or_else(|| {
        Error::Other(format!(
            "Could not parse repository URL: {}",
            resolved.repo_url
        ))
    })?;

    let repo_path = get_repo_path(&display_name, &resolved.version)?;

    if repo_path.exists() {
        let mut rel = get_repo_relative_path(&display_name, &resolved.version);
        if let Some(ref dir) = resolved.repo_directory {
            rel = format!("{rel}/{dir}");
        }
        return Ok(FetchResult {
            package: resolved.name.clone(),
            version: resolved.version.clone(),
            path: rel,
            success: true,
            error: None,
            registry: Some(resolved.registry),
        });
    }

    if let Some(parent) = repo_path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let clone_url = authenticated_clone_url(&resolved.repo_url);
    let clone = clone_at_tag(&clone_url, &repo_path, &resolved.version);

    if !clone.success {
        return Ok(FetchResult {
            package: resolved.name.clone(),
            version: resolved.version.clone(),
            path: get_repo_relative_path(&display_name, &resolved.version),
            success: false,
            error: clone.error,
            registry: Some(resolved.registry),
        });
    }

    remove_git_dir(&repo_path);

    let mut rel = get_repo_relative_path(&display_name, &resolved.version);
    if let Some(ref dir) = resolved.repo_directory {
        rel = format!("{rel}/{dir}");
    }

    Ok(FetchResult {
        package: resolved.name.clone(),
        version: resolved.version.clone(),
        path: rel,
        success: true,
        error: clone.error,
        registry: Some(resolved.registry),
    })
}

pub fn fetch_repo_source(resolved: &ResolvedRepo) -> Result<FetchResult> {
    let repo_path = get_repo_path(&resolved.display_name, &resolved.git_ref)?;

    if repo_path.exists() {
        return Ok(FetchResult {
            package: resolved.display_name.clone(),
            version: resolved.git_ref.clone(),
            path: get_repo_relative_path(&resolved.display_name, &resolved.git_ref),
            success: true,
            error: None,
            registry: None,
        });
    }

    if let Some(parent) = repo_path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let clone_url = authenticated_clone_url(&resolved.repo_url);
    let clone = clone_at_ref(&clone_url, &repo_path, &resolved.git_ref);

    if !clone.success {
        return Ok(FetchResult {
            package: resolved.display_name.clone(),
            version: resolved.git_ref.clone(),
            path: get_repo_relative_path(&resolved.display_name, &resolved.git_ref),
            success: false,
            error: clone.error,
            registry: None,
        });
    }

    remove_git_dir(&repo_path);

    Ok(FetchResult {
        package: resolved.display_name.clone(),
        version: resolved.git_ref.clone(),
        path: get_repo_relative_path(&resolved.display_name, &resolved.git_ref),
        success: true,
        error: clone.error,
        registry: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("opensrc_{name}_{nanos}"))
    }

    fn run_git(args: &[&str]) -> std::process::Output {
        Command::new("git").args(args).output().unwrap()
    }

    fn run_git_ok(args: &[&str]) {
        let output = run_git(args);
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            stderr_string(&output)
        );
    }

    fn create_repo() -> (PathBuf, String) {
        let root = test_dir("repo");
        fs::create_dir_all(&root).unwrap();
        let repo = root.join("origin");
        fs::create_dir_all(&repo).unwrap();
        let repo_str = repo.to_string_lossy();

        run_git_ok(&["-C", &repo_str, "init", "--initial-branch", "main"]);
        fs::write(repo.join("file.txt"), "main\n").unwrap();
        run_git_ok(&["-C", &repo_str, "add", "file.txt"]);
        run_git_ok(&[
            "-C",
            &repo_str,
            "-c",
            "user.name=opensrc-test",
            "-c",
            "user.email=opensrc-test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "main",
        ]);
        run_git_ok(&["-C", &repo_str, "tag", "v1.0.0"]);
        run_git_ok(&["-C", &repo_str, "checkout", "-b", "feature"]);
        fs::write(repo.join("file.txt"), "feature\n").unwrap();
        run_git_ok(&["-C", &repo_str, "add", "file.txt"]);
        run_git_ok(&[
            "-C",
            &repo_str,
            "-c",
            "user.name=opensrc-test",
            "-c",
            "user.email=opensrc-test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            "feature",
        ]);
        let output = run_git(&["-C", &repo_str, "rev-parse", "HEAD"]);
        assert!(output.status.success(), "{}", stderr_string(&output));
        let feature_sha = String::from_utf8_lossy(&output.stdout).trim().to_string();

        (repo, feature_sha)
    }

    #[test]
    fn clone_at_ref_clones_branch() {
        let (repo, _) = create_repo();
        let target = test_dir("branch_target");

        let result = clone_at_ref(&repo.to_string_lossy(), &target, "feature");

        assert!(result.success, "{:?}", result.error);
        assert_eq!(
            fs::read_to_string(target.join("file.txt")).unwrap(),
            "feature\n"
        );
    }

    #[test]
    fn clone_at_ref_clones_tag() {
        let (repo, _) = create_repo();
        let target = test_dir("tag_target");

        let result = clone_at_ref(&repo.to_string_lossy(), &target, "v1.0.0");

        assert!(result.success, "{:?}", result.error);
        assert_eq!(
            fs::read_to_string(target.join("file.txt")).unwrap(),
            "main\n"
        );
    }

    #[test]
    fn clone_at_ref_clones_commit_sha() {
        let (repo, sha) = create_repo();
        let target = test_dir("sha_target");

        let result = clone_at_ref(&repo.to_string_lossy(), &target, &sha);

        assert!(result.success, "{:?}", result.error);
        assert_eq!(
            fs::read_to_string(target.join("file.txt")).unwrap(),
            "feature\n"
        );
    }

    #[test]
    fn clone_at_ref_clones_short_commit_sha() {
        let (repo, sha) = create_repo();
        let target = test_dir("short_sha_target");
        let short_sha = &sha[..7];

        let result = clone_at_ref(&repo.to_string_lossy(), &target, short_sha);

        assert!(result.success, "{:?}", result.error);
        assert_eq!(
            fs::read_to_string(target.join("file.txt")).unwrap(),
            "feature\n"
        );
    }

    #[test]
    fn clone_at_ref_fails_missing_explicit_ref_without_fallback() {
        let (repo, _) = create_repo();
        let target = test_dir("missing_target");

        let result = clone_at_ref(&repo.to_string_lossy(), &target, "missing-ref");

        assert!(!result.success);
        assert!(result
            .error
            .as_deref()
            .unwrap_or("")
            .contains("Failed to fetch explicit ref"));
        assert!(!target.exists());
    }
}
