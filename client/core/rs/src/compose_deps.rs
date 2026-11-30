//! Finds the local files a Stack's compose files pull in through
//! Compose `include:` and `services.*.extends.file`, so they can be
//! tracked like the Stack's own files: read into the remote / deployed
//! contents, diffed ("Config Changed"), and acted on by
//! `DeployStackIfChanged` (`requires = Redeploy`, whole stack).
//!
//! Discovered files are for tracking only. They are never passed to
//! `docker compose -f`, Compose already follows them itself.
//!
//! Core (repo Stacks) and Periphery (deploys, files on host Stacks)
//! both run this code, so they produce the same paths. If only one
//! side discovered a file, it would show up only in the latest or only
//! in the deployed contents, and the Stack would look changed forever.
//!
//! This crate has no YAML parser. Callers pass `parse`, which is
//! `serde_yaml_ng::from_str` on both sides.

use std::{
  collections::{HashMap, HashSet},
  path::{Component, Path, PathBuf},
};

use anyhow::anyhow;
use indexmap::IndexMap;
use serde::Deserialize;

use crate::entities::stack::{
  Stack, StackFileRequires, StackRemoteFileContents,
};

/// The parts of a compose file which reference other local files.
/// Everything else in the file is ignored.
#[derive(Debug, Default, Deserialize)]
pub struct ComposeRefs {
  #[serde(default)]
  include: Option<OneOrMany<IncludeEntry>>,
  #[serde(default)]
  services: Option<IndexMap<String, Option<ServiceRefs>>>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum OneOrMany<T> {
  One(T),
  Many(Vec<T>),
}

impl<T> OneOrMany<T> {
  fn into_vec(self) -> Vec<T> {
    match self {
      OneOrMany::One(one) => vec![one],
      OneOrMany::Many(many) => many,
    }
  }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum IncludeEntry {
  /// `- ../common/base.yml`
  Path(String),
  /// `- path: [a.yml, b.yml]`, `env_file: ...`
  Long {
    path: OneOrMany<String>,
    #[serde(default)]
    env_file: Option<OneOrMany<String>>,
  },
}

#[derive(Debug, Default, Deserialize)]
struct ServiceRefs {
  #[serde(default)]
  extends: Option<Extends>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Extends {
  /// `extends: other-service`, in the same file.
  Service(#[allow(dead_code)] String),
  /// `extends: { file: ../common/base.yml, service: app }`
  Long {
    #[serde(default)]
    file: Option<String>,
  },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RefKind {
  /// A compose file: tracked, and parsed for further references.
  Compose,
  /// An include's env file: tracked only.
  Env,
}

impl ComposeRefs {
  /// The referenced paths as written, in file order:
  /// includes first, then `extends.file` by service.
  fn references(self) -> Vec<(String, RefKind)> {
    let mut res = Vec::new();
    for entry in
      self.include.map(OneOrMany::into_vec).unwrap_or_default()
    {
      match entry {
        IncludeEntry::Path(path) => {
          res.push((path, RefKind::Compose))
        }
        IncludeEntry::Long { path, env_file } => {
          res.extend(
            path
              .into_vec()
              .into_iter()
              .map(|p| (p, RefKind::Compose)),
          );
          res.extend(
            env_file
              .map(OneOrMany::into_vec)
              .unwrap_or_default()
              .into_iter()
              .map(|p| (p, RefKind::Env)),
          );
        }
      }
    }
    for service in self.services.unwrap_or_default().into_values() {
      if let Some(ServiceRefs {
        extends: Some(Extends::Long { file: Some(file) }),
      }) = service
      {
        res.push((file, RefKind::Compose));
      }
    }
    res
  }
}

/// Why a file couldn't be read.
#[derive(Debug)]
pub enum ReadError {
  /// Reported as a missing file.
  NotFound(anyhow::Error),
  /// Outside the directory the source is confined to.
  /// Skipped, not tracked (Compose still decides whether it's valid).
  Outside,
  /// Reported as a file error.
  Other(anyhow::Error),
}

/// Reads files by their path relative to the Stack's run directory.
pub trait FileSource {
  fn read(&self, path: &str) -> Result<String, ReadError>;
}

/// Reads from the filesystem.
pub struct DirFileSource<'a> {
  pub run_directory: &'a Path,
  /// For repo based Stacks, the repo root: files outside it (also via
  /// symlinks) aren't read. A repo's contents are written by whoever can
  /// push to it, and the file contents are shown to everyone who can
  /// read the Stack, so an include must not be able to read eg. the
  /// Core config. `None` for files on host Stacks, whose paths can
  /// already point anywhere on the host.
  pub confine_to: Option<&'a Path>,
}

impl FileSource for DirFileSource<'_> {
  fn read(&self, path: &str) -> Result<String, ReadError> {
    let full_path = self.run_directory.join(path);
    if let Some(root) = self.confine_to {
      let root = root.canonicalize().map_err(|e| {
        ReadError::Other(anyhow!(
          "Failed to resolve the repo root {root:?}: {e}"
        ))
      })?;
      match full_path.canonicalize() {
        Ok(resolved) if resolved.starts_with(&root) => {}
        Ok(_) => return Err(ReadError::Outside),
        Err(e) => return Err(read_error(&full_path, e)),
      }
    }
    std::fs::read_to_string(&full_path)
      .map_err(|e| read_error(&full_path, e))
  }
}

fn read_error(full_path: &Path, e: std::io::Error) -> ReadError {
  let error =
    anyhow!("Failed to read file contents from {full_path:?}: {e}");
  if e.kind() == std::io::ErrorKind::NotFound {
    ReadError::NotFound(error)
  } else {
    ReadError::Other(error)
  }
}

/// For a Stack cloned from a repo: the repo root, the closest
/// directory (from `dir` up) containing `.git`.
pub fn repo_root(dir: &Path) -> Option<PathBuf> {
  dir
    .ancestors()
    .find(|dir| dir.join(".git").exists())
    .map(Path::to_path_buf)
}

/// The files discovered beyond the Stack's own file dependencies.
#[derive(Debug, Default)]
pub struct Discovered {
  /// Read successfully, with `requires = Redeploy`, in discovery
  /// order. Paths are relative to the run directory.
  pub contents: Vec<StackRemoteFileContents>,
  /// Referenced but not found. Each is also in `errors`.
  pub missing: Vec<String>,
  /// Couldn't be read: (path, error).
  pub errors: Vec<(String, anyhow::Error)>,
}

/// [discover] for a [Stack], given the contents of its own file
/// dependencies (`all_file_dependencies`) which were read.
pub fn discover_for_stack(
  stack: &Stack,
  read: &[StackRemoteFileContents],
  source: &impl FileSource,
  parse: impl Fn(&str) -> anyhow::Result<ComposeRefs>,
) -> Discovered {
  let tracked = stack
    .all_file_dependencies()
    .into_iter()
    .map(|file| file.path)
    .collect::<Vec<_>>();
  discover(read, &tracked, stack.compose_file_paths(), source, parse)
}

/// Follows `include` and `extends.file`, recursively, starting from
/// the compose files (`compose_paths`).
///
/// - `read`: the contents of the Stack's own files (`tracked`) which
///   could be read. They aren't read again.
/// - `tracked`: all of the Stack's own file paths (compose, env and
///   config files). A discovered file with the same path stays an
///   explicit file (its own `requires` / `services`), and isn't
///   returned again. Config files are only parsed when a compose file
///   includes / extends them.
///
/// Remote references (http(s), git, oci) and paths using
/// interpolation (`$VAR`, `${VAR}`) are skipped.
pub fn discover(
  read: &[StackRemoteFileContents],
  tracked: &[String],
  compose_paths: &[String],
  source: &impl FileSource,
  parse: impl Fn(&str) -> anyhow::Result<ComposeRefs>,
) -> Discovered {
  let mut known = HashMap::new();
  for path in tracked {
    known.insert(normalize_path(path), None);
  }
  for file in read {
    known.insert(
      normalize_path(&file.path),
      Some(file.contents.clone()),
    );
  }
  let mut walk = Walk {
    source,
    parse,
    known,
    parsed: HashSet::new(),
    res: Discovered::default(),
  };
  for path in compose_paths {
    let path = normalize_path(path);
    if let Some(Some(contents)) = walk.known.get(&path).cloned() {
      walk.visit(&path, &contents);
    }
  }
  walk.res
}

struct Walk<'a, S, P> {
  source: &'a S,
  parse: P,
  /// Normalized path -> contents (None: couldn't be read).
  known: HashMap<String, Option<String>>,
  /// Compose files already parsed (cycle guard).
  parsed: HashSet<String>,
  res: Discovered,
}

impl<S, P> Walk<'_, S, P>
where
  S: FileSource,
  P: Fn(&str) -> anyhow::Result<ComposeRefs>,
{
  fn visit(&mut self, path: &str, contents: &str) {
    if !self.parsed.insert(path.to_string()) {
      return;
    }
    let refs = match (self.parse)(contents) {
      Ok(refs) => refs,
      Err(e) => {
        // Still tracked, Compose reports the error itself.
        tracing::debug!(
          "Not following includes in {path}, it couldn't be parsed: {e:#}"
        );
        return;
      }
    };
    for (reference, kind) in refs.references() {
      let Some(target) = resolve(path, &reference) else {
        continue;
      };
      let contents = self.track(&target);
      if kind == RefKind::Compose
        && let Some(contents) = contents
      {
        self.visit(&target, &contents);
      }
    }
  }

  /// Makes sure `path` is tracked, returning its contents if readable.
  fn track(&mut self, path: &str) -> Option<String> {
    if let Some(contents) = self.known.get(path) {
      return contents.clone();
    }
    let contents = match self.source.read(path) {
      Ok(contents) => {
        self.res.contents.push(StackRemoteFileContents {
          path: path.to_string(),
          contents: contents.clone(),
          services: Vec::new(),
          requires: StackFileRequires::Redeploy,
        });
        Some(contents)
      }
      Err(ReadError::NotFound(e)) => {
        self.res.missing.push(path.to_string());
        self.res.errors.push((path.to_string(), e));
        None
      }
      Err(ReadError::Outside) => {
        tracing::debug!(
          "Not tracking {path}: it's outside the repo the Stack is cloned from"
        );
        None
      }
      Err(ReadError::Other(e)) => {
        self.res.errors.push((path.to_string(), e));
        None
      }
    };
    self.known.insert(path.to_string(), contents.clone());
    contents
  }
}

/// Resolves `reference`, found in the file at `referrer`, the way
/// Compose does: relative to the directory of `referrer`. Both paths
/// are relative to the run directory, or absolute.
/// None if the reference isn't a local, literal path.
fn resolve(referrer: &str, reference: &str) -> Option<String> {
  let reference = reference.trim();
  if reference.is_empty() {
    return None;
  }
  if is_remote(reference) {
    tracing::debug!(
      "Not tracking {reference} (in {referrer}): remote reference"
    );
    return None;
  }
  if reference.contains('$') || reference.starts_with('~') {
    tracing::debug!(
      "Not tracking {reference} (in {referrer}): uses interpolation"
    );
    return None;
  }
  if reference.starts_with('/') {
    return Some(normalize_path(reference));
  }
  let joined = match referrer.rfind('/') {
    Some(i) => format!("{}/{reference}", &referrer[..=i]),
    None => reference.to_string(),
  };
  Some(normalize_path(&joined))
}

fn is_remote(reference: &str) -> bool {
  let lower = reference.to_ascii_lowercase();
  ["http://", "https://", "git@", "git://", "ssh://", "oci://"]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
    || lower.contains(".git#")
    || lower.ends_with(".git")
}

/// Lexically normalizes a path: drops `.` segments and empty segments,
/// and resolves `..` against the segments before it. Leading `..`
/// segments of a relative path are kept (eg. `../common/base.yml`).
/// Symlinks aren't resolved, so both sides get the same path.
pub fn normalize_path(path: &str) -> String {
  let absolute = path.starts_with('/');
  let mut parts: Vec<String> = Vec::new();
  for component in Path::new(path).components() {
    match component {
      Component::Normal(part) => {
        parts.push(part.to_string_lossy().into_owned())
      }
      Component::ParentDir => {
        if parts.last().is_some_and(|last| last != "..") {
          parts.pop();
        } else if !absolute {
          parts.push(String::from(".."));
        }
      }
      Component::CurDir
      | Component::RootDir
      | Component::Prefix(_) => {}
    }
  }
  let joined = parts.join("/");
  if absolute {
    format!("/{joined}")
  } else if joined.is_empty() {
    String::from(".")
  } else {
    joined
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// In memory files. Fixtures are written as JSON, which is YAML too,
  /// since this crate has no YAML parser.
  struct Files(HashMap<&'static str, &'static str>);

  impl FileSource for Files {
    fn read(&self, path: &str) -> Result<String, ReadError> {
      self
        .0
        .get(path)
        .map(|contents| contents.to_string())
        .ok_or_else(|| {
          ReadError::NotFound(anyhow!("{path} not found"))
        })
    }
  }

  fn parse(contents: &str) -> anyhow::Result<ComposeRefs> {
    Ok(serde_json::from_str(contents)?)
  }

  /// Reads the compose files like the callers do (the explicit files),
  /// then discovers.
  fn run(
    files: &[(&'static str, &'static str)],
    compose_paths: &[&str],
  ) -> Discovered {
    run_tracked(files, compose_paths, &[])
  }

  fn run_tracked(
    files: &[(&'static str, &'static str)],
    compose_paths: &[&str],
    other_tracked: &[&str],
  ) -> Discovered {
    let source = Files(files.iter().copied().collect());
    let tracked = compose_paths
      .iter()
      .chain(other_tracked)
      .map(|p| p.to_string())
      .collect::<Vec<_>>();
    let read = tracked
      .iter()
      .filter_map(|path| {
        Some(StackRemoteFileContents {
          path: path.clone(),
          contents: source.read(path).ok()?,
          services: Vec::new(),
          requires: StackFileRequires::Redeploy,
        })
      })
      .collect::<Vec<_>>();
    let compose_paths = compose_paths
      .iter()
      .map(|p| p.to_string())
      .collect::<Vec<_>>();
    discover(&read, &tracked, &compose_paths, &source, parse)
  }

  fn paths(discovered: &Discovered) -> Vec<&str> {
    discovered
      .contents
      .iter()
      .map(|f| f.path.as_str())
      .collect()
  }

  const EMPTY: &str = "{}";

  #[test]
  fn include_string() {
    let res = run(
      &[
        ("compose.yaml", r#"{"include": "a.yml"}"#),
        ("a.yml", EMPTY),
      ],
      &["compose.yaml"],
    );
    assert_eq!(paths(&res), ["a.yml"]);
    assert_eq!(res.contents[0].requires, StackFileRequires::Redeploy);
    assert!(res.contents[0].services.is_empty());
    assert!(res.missing.is_empty() && res.errors.is_empty());
  }

  #[test]
  fn include_list_of_strings() {
    let res = run(
      &[
        ("compose.yaml", r#"{"include": ["a.yml", "b.yml"]}"#),
        ("a.yml", EMPTY),
        ("b.yml", EMPTY),
      ],
      &["compose.yaml"],
    );
    assert_eq!(paths(&res), ["a.yml", "b.yml"]);
  }

  #[test]
  fn include_long_form() {
    let res = run(
      &[
        (
          "compose.yaml",
          r#"{"include": [
            {"path": "a.yml", "project_directory": "x"},
            {"path": ["b.yml", "c.yml"], "env_file": "b.env"},
            {"path": "d.yml", "env_file": ["d1.env", "d2.env"]}
          ]}"#,
        ),
        ("a.yml", EMPTY),
        ("b.yml", EMPTY),
        ("c.yml", EMPTY),
        ("b.env", "FOO=1"),
        ("d.yml", EMPTY),
        ("d1.env", "A=1"),
        ("d2.env", "B=2"),
      ],
      &["compose.yaml"],
    );
    assert_eq!(
      paths(&res),
      [
        "a.yml", "b.yml", "c.yml", "b.env", "d.yml", "d1.env",
        "d2.env"
      ]
    );
  }

  #[test]
  fn env_files_are_not_parsed() {
    // Valid JSON / YAML with an include, but an env file: not followed.
    let res = run(
      &[
        (
          "compose.yaml",
          r#"{"include": [{"path": "a.yml", "env_file": "x.env"}]}"#,
        ),
        ("a.yml", EMPTY),
        ("x.env", r#"{"include": "never.yml"}"#),
      ],
      &["compose.yaml"],
    );
    assert_eq!(paths(&res), ["a.yml", "x.env"]);
    assert!(res.missing.is_empty());
  }

  #[test]
  fn extends_file() {
    let res = run(
      &[
        (
          "compose.yaml",
          r#"{"services": {
            "app": {"image": "x", "extends": {"file": "base.yml", "service": "app"}},
            "same_file": {"extends": "app"},
            "no_file": {"extends": {"service": "app"}},
            "plain": {"image": "y"},
            "empty": null
          }}"#,
        ),
        ("base.yml", EMPTY),
      ],
      &["compose.yaml"],
    );
    assert_eq!(paths(&res), ["base.yml"]);
  }

  #[test]
  fn nested_includes_resolve_relative_to_their_file() {
    let res = run(
      &[
        (
          "host/compose.yaml",
          r#"{"include": ["../common/networks.yml", "../common/base.yml"]}"#,
        ),
        ("common/networks.yml", EMPTY),
        (
          "common/base.yml",
          r#"{"include": ["../traefik.yml", "./vmagent.yml"]}"#,
        ),
        ("traefik.yml", EMPTY),
        ("common/vmagent.yml", EMPTY),
      ],
      &["host/compose.yaml"],
    );
    assert_eq!(
      paths(&res),
      [
        "common/networks.yml",
        "common/base.yml",
        "traefik.yml",
        "common/vmagent.yml"
      ]
    );
  }

  #[test]
  fn paths_above_the_run_directory() {
    // The run directory is the host directory: its compose file is at
    // the top, the shared files are above it.
    let res = run(
      &[
        ("compose.yaml", r#"{"include": ["../common/base.yml"]}"#),
        ("../common/base.yml", r#"{"include": ["../traefik.yml"]}"#),
        ("../traefik.yml", EMPTY),
      ],
      &["compose.yaml"],
    );
    assert_eq!(paths(&res), ["../common/base.yml", "../traefik.yml"]);
  }

  #[test]
  fn include_inside_extended_file() {
    let res = run(
      &[
        (
          "compose.yaml",
          r#"{"services": {"app": {"extends": {"file": "ext/base.yml", "service": "app"}}}}"#,
        ),
        ("ext/base.yml", r#"{"include": ["inc.yml"]}"#),
        ("ext/inc.yml", EMPTY),
      ],
      &["compose.yaml"],
    );
    assert_eq!(paths(&res), ["ext/base.yml", "ext/inc.yml"]);
  }

  #[test]
  fn extends_inside_included_file() {
    let res = run(
      &[
        ("compose.yaml", r#"{"include": ["inc/app.yml"]}"#),
        (
          "inc/app.yml",
          r#"{"services": {"app": {"extends": {"file": "../base.yml", "service": "app"}}}}"#,
        ),
        ("base.yml", EMPTY),
      ],
      &["compose.yaml"],
    );
    assert_eq!(paths(&res), ["inc/app.yml", "base.yml"]);
  }

  #[test]
  fn cycles_and_duplicates() {
    let res = run(
      &[
        (
          "compose.yaml",
          r#"{"include": ["a.yml", "./b.yml", "a.yml"]}"#,
        ),
        ("a.yml", r#"{"include": ["b.yml", "compose.yaml"]}"#),
        ("b.yml", r#"{"include": ["sub/../a.yml"]}"#),
      ],
      &["compose.yaml"],
    );
    assert_eq!(paths(&res), ["a.yml", "b.yml"]);
  }

  #[test]
  fn several_compose_files_share_includes() {
    let res = run(
      &[
        ("compose.yaml", r#"{"include": ["shared.yml"]}"#),
        (
          "compose.override.yaml",
          r#"{"include": ["shared.yml", "o.yml"]}"#,
        ),
        ("shared.yml", EMPTY),
        ("o.yml", EMPTY),
      ],
      &["compose.yaml", "compose.override.yaml"],
    );
    assert_eq!(paths(&res), ["shared.yml", "o.yml"]);
  }

  #[test]
  fn remote_and_interpolated_are_skipped() {
    let res = run(
      &[
        (
          "compose.yaml",
          r#"{"include": [
            "https://example.com/compose.yaml",
            "http://example.com/compose.yaml",
            "git@github.com:org/repo.git",
            "https://github.com/org/repo.git#main:compose.yaml",
            "oci://registry.example.com/compose:1",
            "${COMMON_DIR}/base.yml",
            "$COMMON_DIR/base.yml",
            "~/base.yml",
            "local.yml"
          ],
          "services": {"app": {"extends": {"file": "${BASE}", "service": "app"}}}}"#,
        ),
        ("local.yml", EMPTY),
      ],
      &["compose.yaml"],
    );
    assert_eq!(paths(&res), ["local.yml"]);
    assert!(res.missing.is_empty() && res.errors.is_empty());
  }

  #[test]
  fn missing_file_is_reported_not_fatal() {
    let res = run(
      &[
        ("compose.yaml", r#"{"include": ["gone.yml", "here.yml"]}"#),
        ("here.yml", EMPTY),
      ],
      &["compose.yaml"],
    );
    assert_eq!(paths(&res), ["here.yml"]);
    assert_eq!(res.missing, ["gone.yml"]);
    assert_eq!(res.errors.len(), 1);
    assert_eq!(res.errors[0].0, "gone.yml");
  }

  #[test]
  fn explicit_entry_wins() {
    // b.yml is also a config file of the Stack (with its own requires /
    // services, set by the caller): not returned as discovered, but its
    // includes are still followed, since Compose includes it.
    let res = run_tracked(
      &[
        ("compose.yaml", r#"{"include": ["a.yml", "./b.yml"]}"#),
        ("a.yml", EMPTY),
        ("b.yml", r#"{"include": ["c.yml"]}"#),
        ("c.yml", EMPTY),
      ],
      &["compose.yaml"],
      &["b.yml"],
    );
    assert_eq!(paths(&res), ["a.yml", "c.yml"]);
  }

  #[test]
  fn config_files_are_not_parsed_unless_included() {
    let res = run_tracked(
      &[
        ("compose.yaml", EMPTY),
        ("config.yml", r#"{"include": ["never.yml"]}"#),
      ],
      &["compose.yaml"],
      &["config.yml"],
    );
    assert!(res.contents.is_empty() && res.missing.is_empty());
  }

  #[test]
  fn explicit_compose_files_reached_again_are_not_duplicated() {
    let res = run(
      &[
        (
          "compose.yaml",
          r#"{"include": ["./compose.override.yaml"]}"#,
        ),
        ("compose.override.yaml", r#"{"include": ["x.yml"]}"#),
        ("x.yml", EMPTY),
      ],
      &["compose.yaml", "compose.override.yaml"],
    );
    assert_eq!(paths(&res), ["x.yml"]);
  }

  #[test]
  fn unparsable_files_are_tracked_but_not_followed() {
    let res = run(
      &[
        ("compose.yaml", r#"{"include": ["bad.yml", "ok.yml"]}"#),
        ("bad.yml", "not json {"),
        ("ok.yml", r#"{"include": 5}"#),
      ],
      &["compose.yaml"],
    );
    assert_eq!(paths(&res), ["bad.yml", "ok.yml"]);
    assert!(res.errors.is_empty());
  }

  #[test]
  fn normalize() {
    assert_eq!(normalize_path("./a/./b.yml"), "a/b.yml");
    assert_eq!(normalize_path("a/../b.yml"), "b.yml");
    assert_eq!(normalize_path("../common/../x.yml"), "../x.yml");
    assert_eq!(normalize_path("../../x.yml"), "../../x.yml");
    assert_eq!(normalize_path("a//b.yml"), "a/b.yml");
    assert_eq!(normalize_path("/srv/../etc/x.yml"), "/etc/x.yml");
    assert_eq!(normalize_path("/../x.yml"), "/x.yml");
    assert_eq!(normalize_path("a/.."), ".");
  }

  #[test]
  fn resolve_relative_to_referrer() {
    assert_eq!(resolve("compose.yaml", "a.yml").unwrap(), "a.yml");
    assert_eq!(
      resolve("host/compose.yaml", "../common/a.yml").unwrap(),
      "common/a.yml"
    );
    assert_eq!(
      resolve("../common/base.yml", "../traefik.yml").unwrap(),
      "../traefik.yml"
    );
    assert_eq!(
      resolve("a/b.yml", "/abs/x.yml").unwrap(),
      "/abs/x.yml"
    );
    assert_eq!(resolve("/srv/c.yml", "x.yml").unwrap(), "/srv/x.yml");
    assert!(resolve("compose.yaml", "  ").is_none());
  }

  #[test]
  fn dir_source_confines_repo_stacks() {
    let base = std::env::temp_dir()
      .join(format!("komodo-compose-deps-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let repo = base.join("repo");
    let run_directory = repo.join("host");
    std::fs::create_dir_all(&run_directory).unwrap();
    std::fs::create_dir_all(repo.join("common")).unwrap();
    std::fs::write(repo.join("common/base.yml"), "inside").unwrap();
    std::fs::write(base.join("secret.toml"), "secret").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(
      base.join("secret.toml"),
      repo.join("common/link.yml"),
    )
    .unwrap();

    let confined = DirFileSource {
      run_directory: &run_directory,
      confine_to: Some(&repo),
    };
    assert_eq!(
      confined.read("../common/base.yml").unwrap(),
      "inside"
    );
    assert!(matches!(
      confined.read("../../secret.toml"),
      Err(ReadError::Outside)
    ));
    #[cfg(unix)]
    assert!(matches!(
      confined.read("../common/link.yml"),
      Err(ReadError::Outside)
    ));
    assert!(matches!(
      confined.read("../common/gone.yml"),
      Err(ReadError::NotFound(_))
    ));

    let on_host = DirFileSource {
      run_directory: &run_directory,
      confine_to: None,
    };
    assert_eq!(on_host.read("../../secret.toml").unwrap(), "secret");
    assert!(matches!(
      on_host.read("gone.yml"),
      Err(ReadError::NotFound(_))
    ));

    std::fs::create_dir_all(repo.join(".git")).unwrap();
    assert_eq!(repo_root(&run_directory).unwrap(), repo);

    let _ = std::fs::remove_dir_all(&base);
  }
}
