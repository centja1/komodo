//! Compares a Stack's deployed file contents against its latest
//! contents, to tell which files have changed since the last deploy.
//!
//! Used by the Stack list item (the "Config Changed" indicator),
//! `DeployStackIfChanged`, and the resource sync deploy diff, so they
//! all agree on what counts as a change.

use std::collections::HashSet;

use komodo_client::{
  compose_deps::normalize_path,
  entities::{
    FileContents,
    stack::{Stack, StackFileRequires, StackRemoteFileContents},
  },
};

/// Whether file contents differ, ignoring whitespace-only changes:
/// line endings (CRLF / CR vs LF), trailing whitespace on each line,
/// and trailing blank lines. Leading whitespace (indentation) is
/// significant in YAML, so it is compared as is.
pub fn contents_differ(deployed: &str, latest: &str) -> bool {
  deployed != latest && normalize(deployed) != normalize(latest)
}

/// The paths of the files which have changed since the Stack was last
/// deployed, and would be acted on by `DeployStackIfChanged`.
///
/// Empty if the Stack has never been deployed, or there's no latest
/// contents to compare against yet. Callers should also treat a Stack
/// which is down / unknown as unchanged.
pub fn changed_files(stack: &Stack) -> Vec<String> {
  let Some(deployed) = &stack.info.deployed_contents else {
    return Vec::new();
  };
  if is_ui_defined(stack) {
    ui_defined_changed_files(stack, deployed)
  } else if let Some(latest) = &stack.info.remote_contents {
    remote_changed_files(deployed, latest, &explicit_paths(stack))
  } else {
    Vec::new()
  }
}

/// Files on host / repo based Stacks: compare the deployed contents
/// to the latest remote contents (from the last cache refresh).
fn remote_changed_files(
  deployed: &[FileContents],
  latest: &[StackRemoteFileContents],
  explicit: &HashSet<String>,
) -> Vec<String> {
  latest
    .iter()
    // Changes to these files don't require any action,
    // `DeployStackIfChanged` ignores them too.
    .filter(|latest| latest.requires != StackFileRequires::None)
    .filter(|latest| {
      match deployed.iter().find(|d| d.path == latest.path) {
        Some(deployed) => {
          contents_differ(&deployed.contents, &latest.contents)
        }
        // New file since last deploy, unless discovered (see
        // `is_discovered`): then the deployed side never reported it.
        None => !is_discovered(explicit, &latest.path),
      }
    })
    .map(|latest| latest.path.clone())
    .collect()
}

/// Stacks with the compose file defined in the UI (`file_contents`).
/// Only the compose file has latest contents to compare against.
///
/// Periphery reports the deployed compose file as written to disk,
/// after variables and secrets were interpolated into it, so
/// `[[VARIABLE]]` placeholders in the config are matched against
/// any text in the deployed contents. That means a changed variable
/// / secret value doesn't count as a file change, but any change to
/// the text around them does.
fn ui_defined_changed_files(
  stack: &Stack,
  deployed: &[FileContents],
) -> Vec<String> {
  let path = stack
    .config
    .file_paths
    .first()
    .map(String::as_str)
    .unwrap_or("compose.yaml");
  let latest = &stack.config.file_contents;
  let changed = match deployed.iter().find(|d| d.path == path) {
    Some(deployed) if stack.config.skip_secret_interp => {
      contents_differ(&deployed.contents, latest)
    }
    Some(deployed) => !matches_interpolated(
      &normalize(latest),
      &normalize(&deployed.contents),
    ),
    None => true,
  };
  if changed {
    vec![path.to_string()]
  } else {
    Vec::new()
  }
}

/// The Stack's own file paths (compose, tracked env and config files),
/// normalized. Any other tracked file was discovered through a compose
/// file's `include` / `extends.file` (see `komodo_client::compose_deps`).
pub fn explicit_paths(stack: &Stack) -> HashSet<String> {
  stack
    .all_file_dependencies()
    .iter()
    .map(|file| normalize_path(&file.path))
    .collect()
}

/// Whether `path` was discovered through `include` / `extends.file`,
/// rather than being one of the Stack's own files.
///
/// A discovered file which is in the latest contents but not in the
/// deployed contents is not a change: the deployed side never reported
/// it. Either the Stack was deployed before files were discovered, or
/// by a Periphery which doesn't discover them yet. Treating it as a new
/// file would redeploy forever with such a Periphery. A new include is
/// still noticed, through the change to the file that includes it.
pub fn is_discovered(explicit: &HashSet<String>, path: &str) -> bool {
  !explicit.contains(&normalize_path(path))
}

/// Mirrors how `RefreshStackCache` picks the Stack's file source.
fn is_ui_defined(stack: &Stack) -> bool {
  !stack.config.files_on_host
    && stack.config.repo.is_empty()
    && stack.config.linked_repo.is_empty()
    && !stack.config.file_contents.is_empty()
}

fn normalize(contents: &str) -> String {
  let contents = contents.replace("\r\n", "\n").replace('\r', "\n");
  let mut res = contents
    .lines()
    .map(str::trim_end)
    .collect::<Vec<_>>()
    .join("\n");
  res.truncate(res.trim_end().len());
  res
}

/// Whether `interpolated` could be `template` with each `[[...]]`
/// placeholder replaced by some single-line text (possibly empty).
///
/// Placeholders don't match across lines, so lines added after a
/// placeholder still count as a change. The flip side: a variable /
/// secret with a multi-line value makes the file always look changed.
fn matches_interpolated(template: &str, interpolated: &str) -> bool {
  let literals = split_placeholders(template);
  if literals.len() == 1 {
    // No placeholders
    return template == interpolated;
  }
  let pattern = literals
    .iter()
    .map(|literal| regex::escape(literal))
    .collect::<Vec<_>>()
    .join("[^\\n]*");
  match regex::Regex::new(&format!("^{pattern}$")) {
    Ok(regex) => regex.is_match(interpolated),
    // Eg. exceeds the regex size limit. Can't tell, so report a change
    // rather than hide one.
    Err(_) => false,
  }
}

/// The literal text around the `[[...]]` placeholders. A template with
/// N placeholders gives N + 1 literals (some possibly empty).
/// No placeholders gives a single literal.
fn split_placeholders(template: &str) -> Vec<&str> {
  let mut literals = Vec::new();
  let mut rest = template;
  while let Some(start) = rest.find("[[")
    && let Some(len) = rest[start + 2..].find("]]")
  {
    literals.push(&rest[..start]);
    rest = &rest[start + 2 + len + 2..];
  }
  literals.push(rest);
  literals
}

#[cfg(test)]
mod tests {
  use super::*;

  fn file(path: &str, contents: &str) -> FileContents {
    FileContents {
      path: path.to_string(),
      contents: contents.to_string(),
    }
  }

  fn latest(path: &str, contents: &str) -> StackRemoteFileContents {
    StackRemoteFileContents {
      path: path.to_string(),
      contents: contents.to_string(),
      services: Vec::new(),
      requires: StackFileRequires::Redeploy,
    }
  }

  fn explicit(paths: &[&str]) -> HashSet<String> {
    paths.iter().map(|p| normalize_path(p)).collect()
  }

  const TRAEFIK_OLD: &str =
    "services:\n  traefik:\n    image: traefik@sha256:aaa\n";
  const TRAEFIK_NEW: &str =
    "services:\n  traefik:\n    image: traefik@sha256:bbb\n";
  const COMPOSE: &str = "include:\n  - ../common/base.yml\n";

  #[test]
  fn changed_included_file_is_reported() {
    let deployed = [
      file("compose.yaml", COMPOSE),
      file("../common/base.yml", "include:\n  - ../traefik.yml\n"),
      file("../traefik.yml", TRAEFIK_OLD),
    ];
    let latest = [
      latest("compose.yaml", COMPOSE),
      latest("../common/base.yml", "include:\n  - ../traefik.yml\n"),
      latest("../traefik.yml", TRAEFIK_NEW),
    ];
    assert_eq!(
      remote_changed_files(
        &deployed,
        &latest,
        &explicit(&["compose.yaml"])
      ),
      ["../traefik.yml"]
    );
  }

  #[test]
  fn discovered_file_never_deployed_is_not_a_change() {
    // Deployed before discovery, or by a Periphery without it.
    let deployed = [file("compose.yaml", COMPOSE)];
    let latest = [
      latest("compose.yaml", COMPOSE),
      latest("../common/base.yml", TRAEFIK_NEW),
    ];
    assert!(
      remote_changed_files(
        &deployed,
        &latest,
        &explicit(&["compose.yaml"])
      )
      .is_empty()
    );
  }

  #[test]
  fn explicit_file_never_deployed_is_still_new() {
    let deployed = [file("compose.yaml", COMPOSE)];
    let latest = [
      latest("compose.yaml", COMPOSE),
      latest("compose.override.yaml", TRAEFIK_NEW),
    ];
    assert_eq!(
      remote_changed_files(
        &deployed,
        &latest,
        &explicit(&["compose.yaml", "./compose.override.yaml"])
      ),
      ["compose.override.yaml"]
    );
  }

  #[test]
  fn discovered_is_by_normalized_path() {
    let explicit = explicit(&["./compose.yaml", "sub/../env/.env"]);
    assert!(!is_discovered(&explicit, "compose.yaml"));
    assert!(!is_discovered(&explicit, "env/.env"));
    assert!(is_discovered(&explicit, "../common/base.yml"));
  }

  /// In memory files, for discovery with the real YAML parser.
  struct Files(Vec<(&'static str, &'static str)>);

  impl komodo_client::compose_deps::FileSource for Files {
    fn read(
      &self,
      path: &str,
    ) -> Result<String, komodo_client::compose_deps::ReadError> {
      self
        .0
        .iter()
        .find(|(p, _)| *p == path)
        .map(|(_, contents)| contents.to_string())
        .ok_or_else(|| {
          komodo_client::compose_deps::ReadError::NotFound(
            anyhow::anyhow!("{path} not found"),
          )
        })
    }
  }

  #[test]
  fn discovery_parses_compose_yaml() {
    use komodo_client::compose_deps::{FileSource, discover};
    let files = Files(vec![
      (
        "compose.yaml",
        "include:\n  - ../common/networks.yml\n  - path: ../common/base.yml\n    env_file: ../common/base.env\n  - path:\n      - a.yml\n      - b.yml\n",
      ),
      ("../common/networks.yml", "networks:\n  web: {}\n"),
      ("../common/base.yml", "include: ../traefik.yml\n"),
      ("../common/base.env", "FOO=1\n"),
      ("../traefik.yml", TRAEFIK_OLD),
      (
        "a.yml",
        "x-common: &common\n  restart: always\nservices:\n  app:\n    <<: *common\n    extends:\n      file: ./ext/base.yml\n      service: app\n  web:\n    extends: app\n",
      ),
      ("ext/base.yml", "services:\n  app:\n    image: nginx\n"),
      ("b.yml", "services:\n"),
    ]);
    let read =
      [latest("compose.yaml", &files.read("compose.yaml").unwrap())];
    let res = discover(
      &read,
      &[String::from("compose.yaml")],
      &[String::from("compose.yaml")],
      &files,
      |contents| Ok(serde_yaml_ng::from_str(contents)?),
    );
    let paths = res
      .contents
      .iter()
      .map(|f| f.path.as_str())
      .collect::<Vec<_>>();
    assert_eq!(
      paths,
      [
        "../common/networks.yml",
        "../common/base.yml",
        "../traefik.yml",
        "../common/base.env",
        "a.yml",
        "ext/base.yml",
        "b.yml",
      ]
    );
    assert!(res.missing.is_empty() && res.errors.is_empty());
  }

  #[test]
  fn whitespace_only_changes_are_ignored() {
    let a = "services:\n  app:\n    image: nginx\n";
    assert!(!contents_differ(a, a));
    assert!(!contents_differ(
      a,
      "services:\r\n  app:  \r\n    image: nginx\r\n\r\n"
    ));
    assert!(!contents_differ(
      a,
      "services:\n  app:\n    image: nginx"
    ));
  }

  #[test]
  fn content_and_indentation_changes_count() {
    let a = "services:\n  app:\n    image: nginx\n";
    assert!(contents_differ(
      a,
      "services:\n  app:\n    image: caddy\n"
    ));
    assert!(contents_differ(
      a,
      "services:\n  app:\n  image: nginx\n"
    ));
  }

  #[test]
  fn placeholders_match_interpolated_values() {
    let template = "environment:\n  PASSWORD: [[DB_PASSWORD]]\n  USER: [[DB_USER]]";
    assert!(matches_interpolated(
      template,
      "environment:\n  PASSWORD: hunter2\n  USER: admin"
    ));
    // Empty value
    assert!(matches_interpolated(
      template,
      "environment:\n  PASSWORD: \n  USER: admin"
    ));
    // Unresolved placeholder left as is
    assert!(matches_interpolated(
      template,
      "environment:\n  PASSWORD: [[DB_PASSWORD]]\n  USER: admin"
    ));
  }

  #[test]
  fn changes_around_placeholders_count() {
    let template = "environment:\n  PASSWORD: [[DB_PASSWORD]]\n  USER: [[DB_USER]]";
    assert!(!matches_interpolated(
      template,
      "environment:\n  PASS: hunter2\n  USER: admin"
    ));
    assert!(!matches_interpolated(
      template,
      "environment:\n  PASSWORD: hunter2\n  USER: admin\n  EXTRA: 1"
    ));
    assert!(!matches_interpolated(
      template,
      "environment:\n  PASSWORD: hunter2"
    ));
  }

  #[test]
  fn placeholders_stay_on_their_line() {
    // Known limitation: multi-line values look like a change.
    assert!(!matches_interpolated(
      "KEY: [[CERT]]",
      "KEY: line1\nline2"
    ));
    // Regex metacharacters in the literal text are matched literally.
    assert!(matches_interpolated("a.b*(c) [[X]] $", "a.b*(c) v $"));
    assert!(!matches_interpolated("a.b [[X]]", "aXb v"));
  }

  #[test]
  fn placeholder_edge_cases() {
    assert!(matches_interpolated("[[A]]", "anything"));
    assert!(matches_interpolated("[[A]][[B]]", ""));
    assert!(!matches_interpolated("[[A]]", "two\nlines"));
    assert!(matches_interpolated("x[[A]]x", "xx"));
    assert!(!matches_interpolated("x[[A]]x", "x"));
    // Unclosed brackets are literal
    assert!(matches_interpolated("a [[b", "a [[b"));
    assert!(!matches_interpolated("a [[b", "a b"));
  }
}
