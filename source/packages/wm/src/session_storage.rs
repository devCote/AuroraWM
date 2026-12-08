use std::{
  fs::{self, File, OpenOptions},
  io::{self, BufWriter, Read, Write},
  os::windows::fs::OpenOptionsExt,
  path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};
use uuid::Uuid;

use super::{validate, Session};

const PRIMARY: &str = "session.json";
const PREVIOUS: &str = "session.previous.json";
const LIMIT: u64 = 4_000_000;

pub(super) struct Loaded {
  pub session: Session,
  pub fallback: bool,
}

enum SnapshotRead {
  Missing,
  Valid(Session),
  Invalid(Vec<u8>),
}

fn inspect(path: &Path) -> Result<SnapshotRead> {
  let file = match File::open(path) {
    Ok(file) => file,
    Err(e) if e.kind() == io::ErrorKind::NotFound => {
      return Ok(SnapshotRead::Missing)
    }
    Err(e) => return Err(e.into()),
  };
  // Bound even a file that grows between metadata and read.
  let mut bytes = Vec::new();
  file.take(LIMIT + 1).read_to_end(&mut bytes)?;
  if bytes.len() as u64 > LIMIT {
    bail!("Session file too large");
  }
  match serde_json::from_slice::<Session>(&bytes) {
    Ok(session) if validate(&session).is_ok() => {
      Ok(SnapshotRead::Valid(session))
    }
    _ => Ok(SnapshotRead::Invalid(bytes)),
  }
}

fn read(path: &Path) -> Result<Option<Session>> {
  match inspect(path)? {
    SnapshotRead::Missing => Ok(None),
    SnapshotRead::Valid(session) => Ok(Some(session)),
    SnapshotRead::Invalid(_) => {
      bail!("Invalid session snapshot: {}", path.display())
    }
  }
}

fn history_stamp(path: &Path) -> Option<u128> {
  path
    .file_name()?
    .to_str()?
    .strip_prefix("snapshot-")?
    .strip_suffix(".json")?
    .split('-')
    .next()?
    .parse()
    .ok()
}

fn history(dir: &Path) -> Result<Vec<PathBuf>> {
  let entries = match fs::read_dir(dir.join("history")) {
    Ok(entries) => entries,
    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
    Err(e) => return Err(e.into()),
  };
  let mut paths = Vec::new();
  for entry in entries {
    let entry = entry?;
    let path = entry.path();
    if entry.file_type()?.is_file() && history_stamp(&path).is_some() {
      paths.push(path);
    }
  }
  paths.sort_unstable_by(|a, b| {
    history_stamp(a)
      .cmp(&history_stamp(b))
      .then_with(|| a.cmp(b))
  });
  Ok(paths)
}

pub(super) fn load(dir: &Path) -> Result<Option<Loaded>> {
  let primary = read(&dir.join(PRIMARY));
  if let Ok(Some(session)) = primary {
    return Ok(Some(Loaded {
      session,
      fallback: false,
    }));
  }
  let previous = read(&dir.join(PREVIOUS));
  if let Ok(Some(session)) = previous {
    return Ok(Some(Loaded {
      session,
      fallback: true,
    }));
  }
  let backups = history(dir)?;
  if let Some(session) =
    backups.iter().rev().find_map(|p| read(p).ok().flatten())
  {
    return Ok(Some(Loaded {
      session,
      fallback: true,
    }));
  }
  primary?;
  previous?;
  if !backups.is_empty() {
    bail!("No valid session in history");
  }
  Ok(None)
}

struct Staged(PathBuf);

impl Staged {
  fn new(destination: &Path, bytes: &[u8]) -> Result<Self> {
    let path = destination
      .with_file_name(format!("session-{}.tmp", Uuid::new_v4()));
    let file = OpenOptions::new()
      .create_new(true)
      .write(true)
      .open(&path)?;
    let staged = Self(path);
    let mut writer = BufWriter::new(file);
    writer.write_all(bytes)?;
    writer.flush()?;
    writer.get_ref().sync_all()?;
    Ok(staged)
  }

  fn replace(self, destination: &Path) -> Result<()> {
    // On Windows std rename uses same-volume replacement. Both names
    // are in the same directory and the source has already been flushed.
    fs::rename(&self.0, destination).context("Replace session snapshot")
  }
}

impl Drop for Staged {
  fn drop(&mut self) {
    let _ = fs::remove_file(&self.0);
  }
}

fn encode(snapshot: &Session) -> Result<Vec<u8>> {
  let mut bytes = serde_json::to_vec(snapshot)?;
  bytes.push(b'\n');
  if bytes.len() as u64 > LIMIT {
    bail!("Session file too large");
  }
  Ok(bytes)
}

pub(super) fn save(
  dir: &Path,
  candidate: &Session,
  manual: bool,
) -> Result<()> {
  validate(candidate)?;
  fs::create_dir_all(dir)?;
  let _writer = OpenOptions::new()
    .read(true)
    .write(true)
    .create(true)
    .truncate(false)
    .share_mode(0)
    .open(dir.join("session.lock"))
    .context("Session writer is busy or unavailable")?;
  let primary = dir.join(PRIMARY);
  let staged = Staged::new(&primary, &encode(candidate)?)?;
  let primary_read =
    inspect(&primary).context("Read old primary before replacement")?;
  let previous = dir.join(PREVIOUS);
  let old_primary = match primary_read {
    SnapshotRead::Valid(snapshot) => Some(snapshot),
    SnapshotRead::Missing => None,
    SnapshotRead::Invalid(bytes) => {
      if !manual {
        bail!("Invalid primary requires manual recovery");
      }
      // Preserve exact rejected bytes separately, not as a valid
      // generation.
      let rejected = dir.join(format!("rejected-{}.json", Uuid::new_v4()));
      Staged::new(&rejected, &bytes)?.replace(&rejected)?;
      None
    }
  };
  let old = if old_primary.is_none() {
    match inspect(&previous).context("Read previous before replacement")? {
      SnapshotRead::Valid(snapshot) => Some(snapshot),
      _ => {
        let mut fallback = None;
        for path in history(dir)?.iter().rev() {
          // A genuine I/O error is not evidence of an invalid generation.
          if let SnapshotRead::Valid(snapshot) = inspect(path)? {
            fallback = Some(snapshot);
            break;
          }
        }
        fallback
      }
    }
  } else {
    None
  };
  if !manual && old.is_some() {
    bail!("Fallback snapshot requires manual confirmation");
  }
  let mut prune = Vec::new();
  if let Some(snapshot) = old_primary.as_ref().or(old.as_ref()) {
    let bytes = encode(snapshot)?;
    if manual {
      let history_dir = dir.join("history");
      fs::create_dir_all(&history_dir)?;
      let entries = history(dir)?;
      let remove = entries.len().saturating_sub(7);
      let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
      let archived = history_dir
        .join(format!("snapshot-{stamp:020}-{}.json", Uuid::new_v4()));
      Staged::new(&archived, &bytes)?.replace(&archived)?;
      prune.extend(entries.into_iter().take(remove));
    }
    if old_primary.is_some() {
      // Do not discard an inaccessible previous generation either.
      match inspect(&previous)? {
        SnapshotRead::Invalid(bytes) => {
          let rejected =
            dir.join(format!("rejected-{}.json", Uuid::new_v4()));
          Staged::new(&rejected, &bytes)?.replace(&rejected)?;
        }
        _ => {}
      }
      Staged::new(&previous, &bytes)?.replace(&previous)?;
    }
  }
  // Never prune older generations before the candidate is committed.
  staged.replace(&primary)?;
  for path in prune {
    if let Err(err) = fs::remove_file(&path) {
      tracing::warn!(
        "Session committed; history pruning deferred for {}: {err}",
        path.display()
      );
    }
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  struct Temp(PathBuf);
  impl Temp {
    fn new() -> Self {
      let dir = std::env::temp_dir()
        .join(format!("aurora-a09-test-{}", Uuid::new_v4()));
      fs::create_dir(&dir).unwrap();
      Self(dir)
    }
  }
  impl Drop for Temp {
    fn drop(&mut self) {
      let _ = fs::remove_dir_all(&self.0);
    }
  }
  fn snapshot(name: &str) -> Session {
    serde_json::from_value(serde_json::json!({"version":1,"active":name,"workspaces":[
      {"name":name,"monitor":0,"displayed":true,"direction":"horizontal","children":[]}]})).unwrap()
  }
  #[test]
  fn f03_mixed_history_numeric_order_and_recovery() -> Result<()> {
    let dir = Temp::new();
    let folder = dir.0.join("history");
    fs::create_dir(&folder)?;
    let old = folder.join("snapshot-1700000000000000000-old.json");
    let new = folder.join("snapshot-01700000000000000001-new.json");
    fs::write(&old, encode(&snapshot("older"))?)?;
    fs::write(&new, encode(&snapshot("newer"))?)?;
    assert_eq!(history(&dir.0)?, vec![old, new]);
    assert_eq!(load(&dir.0)?.unwrap().session, snapshot("newer"));
    Ok(())
  }

  #[test]
  fn f03_unreadable_primary_is_not_replaced() -> Result<()> {
    let dir = Temp::new();
    save(&dir.0, &snapshot("original"), false)?;
    let path = dir.0.join(PRIMARY);
    let bytes = fs::read(&path)?;
    // FILE_SHARE_WRITE | FILE_SHARE_DELETE, deliberately no READ.
    let guard = OpenOptions::new()
      .write(true)
      .share_mode(2 | 4)
      .open(&path)?;
    assert!(File::open(&path).is_err());
    assert!(save(&dir.0, &snapshot("candidate"), true).is_err());
    drop(guard);
    assert_eq!(fs::read(&path)?, bytes);
    Ok(())
  }

  #[test]
  fn f03_failed_commit_does_not_prune_history() -> Result<()> {
    let dir = Temp::new();
    save(&dir.0, &snapshot("first"), false)?;
    for i in 0..8 {
      save(&dir.0, &snapshot(&i.to_string()), true)?;
    }
    let before = history(&dir.0)?;
    assert_eq!(before.len(), 8);
    let path = dir.0.join(PRIMARY);
    let bytes = fs::read(&path)?;
    let guard = OpenOptions::new()
      .read(true)
      .share_mode(1 | 2)
      .open(&path)?;
    assert!(save(&dir.0, &snapshot("candidate"), true).is_err());
    assert_eq!(fs::read(&path)?, bytes);
    assert!(before.iter().all(|p| p.is_file()));
    drop(guard);
    save(&dir.0, &snapshot("candidate"), true)?;
    assert_eq!(history(&dir.0)?.len(), 8);
    Ok(())
  }

  #[test]
  fn f03_manual_repair_preserves_rejected_bytes() -> Result<()> {
    let dir = Temp::new();
    let bytes = b"{truncated";
    fs::write(dir.0.join(PRIMARY), bytes)?;
    assert!(save(&dir.0, &snapshot("new"), false).is_err());
    save(&dir.0, &snapshot("new"), true)?;
    let rejected = fs::read_dir(&dir.0)?
      .filter_map(|e| e.ok())
      .find(|e| e.file_name().to_string_lossy().starts_with("rejected-"))
      .unwrap();
    assert_eq!(fs::read(rejected.path())?, bytes);
    Ok(())
  }

  #[test]
  fn a09_primary_previous_and_validated_history() -> Result<()> {
    let dir = Temp::new();
    let first = snapshot("first");
    let second = snapshot("second");
    assert!(load(&dir.0)?.is_none());
    save(&dir.0, &first, false)?;
    save(&dir.0, &second, true)?;
    let primary = dir.0.join(PRIMARY);
    let previous = dir.0.join(PREVIOUS);
    let got = load(&dir.0)?.unwrap();
    assert_eq!(got.session, second);
    assert!(!got.fallback);
    for invalid in [
      b"{".as_slice(),
      b"garbage",
      br#"{"version":9,"active":null,"workspaces":[]}"#,
    ] {
      fs::write(&primary, invalid)?;
      let fallback = load(&dir.0)?.unwrap();
      assert!(fallback.fallback);
      assert_eq!(fallback.session, first);
    }
    fs::remove_file(&primary)?;
    fs::write(&previous, b"partial backup")?;
    assert_eq!(load(&dir.0)?.unwrap().session, first);
    save(&dir.0, &second, true)?;
    assert_eq!(fs::read(&previous)?, b"partial backup");
    fs::write(&primary, b"corrupt")?;
    assert_eq!(load(&dir.0)?.unwrap().session, first);
    Ok(())
  }
  #[test]
  fn a09_failed_write_and_failed_replace_keep_good_primary() -> Result<()>
  {
    let dir = Temp::new();
    let first = snapshot("first");
    let second = snapshot("second");
    save(&dir.0, &first, false)?;
    let path = dir.0.join(PRIMARY);
    let bytes = fs::read(&path)?;
    assert!(
      Staged::new(&dir.0.join("missing").join(PRIMARY), b"data").is_err()
    );
    let guard = OpenOptions::new()
      .read(true)
      .share_mode(1 | 2)
      .open(&path)?;
    assert!(save(&dir.0, &second, true).is_err());
    assert_eq!(fs::read(&path)?, bytes);
    assert_eq!(load(&dir.0)?.unwrap().session, first);
    drop(guard);
    assert!(!fs::read_dir(&dir.0)?
      .flatten()
      .any(|e| e.path().extension().is_some_and(|x| x == "tmp")));
    Ok(())
  }
  #[test]
  fn a09_writer_exclusion_and_history_bound() -> Result<()> {
    let dir = Temp::new();
    let first = snapshot("first");
    save(&dir.0, &first, false)?;
    let lock = OpenOptions::new()
      .read(true)
      .write(true)
      .share_mode(0)
      .open(dir.0.join("session.lock"))?;
    let path = dir.0.clone();
    let trial =
      std::thread::spawn(move || save(&path, &snapshot("blocked"), true));
    assert!(trial.join().unwrap().is_err());
    assert_eq!(load(&dir.0)?.unwrap().session, first);
    drop(lock);
    for i in 0..11 {
      save(&dir.0, &snapshot(&i.to_string()), true)?;
    }
    assert_eq!(history(&dir.0)?.len(), 8);
    assert_eq!(load(&dir.0)?.unwrap().session, snapshot("10"));
    Ok(())
  }
  #[test]
  fn a09_process_exit_at_commit_boundaries() -> Result<()> {
    const VAR: &str = "AURORA_A09_TEST_STAGE";
    if let Some(stage) = std::env::var_os(VAR) {
      let dir = PathBuf::from(
        std::env::var_os("AURORA_A09_TEST_DIR")
          .context("missing test directory")?,
      );
      assert!(
        dir.starts_with(std::env::temp_dir())
          && dir
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("aurora-a09-test-")
      );
      let primary = dir.join(PRIMARY);
      let staged = Staged::new(&primary, &encode(&snapshot("new"))?)?;
      if stage != "candidate" {
        let previous = dir.join(PREVIOUS);
        Staged::new(&previous, &fs::read(&primary)?)?
          .replace(&previous)?;
      }
      if stage == "committed" {
        staged.replace(&primary)?;
      }
      // Simulate abrupt process termination without RAII cleanup.
      std::process::exit(23);
    }
    for (stage, expected) in [
      ("candidate", "old"),
      ("backup", "old"),
      ("committed", "new"),
    ] {
      let dir = Temp::new();
      save(&dir.0, &snapshot("old"), false)?;
      let mut child=std::process::Command::new(std::env::current_exe()?)
        .args(["--exact","native_session::storage::tests::a09_process_exit_at_commit_boundaries"])
        .env(VAR,stage).env("AURORA_A09_TEST_DIR",&dir.0).spawn()?;
      let deadline =
        std::time::Instant::now() + std::time::Duration::from_secs(8);
      let status = loop {
        if let Some(status) = child.try_wait()? {
          break status;
        }
        if std::time::Instant::now() >= deadline {
          child.kill()?;
          let _ = child.wait();
          bail!("Child timeout");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
      };
      assert_eq!(status.code(), Some(23));
      assert_eq!(load(&dir.0)?.unwrap().session, snapshot(expected));
    }
    Ok(())
  }
}
