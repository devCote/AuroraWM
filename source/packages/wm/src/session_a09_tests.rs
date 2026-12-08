use super::*;

fn identity(
  hwnd: i64,
  pid: u32,
  created: u64,
  marker: Option<u64>,
  elevated: Option<bool>,
) -> LiveIdentity {
  LiveIdentity {
    hwnd,
    pid,
    process_created: created,
    class_name: "class".into(),
    elevated,
    marker,
  }
}
fn node(
  slot: usize,
  app: &str,
  title: &str,
  id: Option<LiveIdentity>,
  size: f32,
) -> Node {
  Node::Window {
    slot,
    app: app.into(),
    title: title.into(),
    identity: id,
    size: Some(size),
    state: WindowState::Tiling,
    placement: [0; 4],
    focus_rank: slot,
  }
}
fn candidate(app: &str, title: &str, id: LiveIdentity) -> Candidate {
  Candidate {
    hwnd: id.hwnd,
    app: app.into(),
    title: title.into(),
    class_name: id.class_name.clone(),
    identity: Some(id),
  }
}
#[test]
fn a09_lifetime_requires_marker_and_consistent_native_evidence() {
  use MatchQuality::*;
  let original = identity(77, 13, 100, Some(88), None);
  let saved = node(0, "app", "same", Some(original.clone()), 1.0);
  let changed_title = candidate("app", "new title", original.clone());
  assert_eq!(
    classify(&[&saved], &[&changed_title], false),
    [(Some(0), Verified)]
  );
  for (live, expected) in [
    (identity(78, 13, 100, Some(88), None), Approximate),
    (identity(77, 14, 100, Some(88), None), Conflict),
    (identity(77, 13, 101, Some(88), None), Conflict),
    (identity(77, 13, 100, Some(99), None), Conflict),
    (identity(77, 13, 100, None, None), Conflict),
    (identity(78, 13, 101, Some(99), None), Approximate),
  ] {
    assert_eq!(
      classify(&[&saved], &[&candidate("app", "same", live)], false)[0].1,
      expected
    );
  }
  let legacy = node(
    0,
    "app",
    "same",
    Some(identity(77, 13, 100, None, None)),
    1.0,
  );
  assert_eq!(
    classify(&[&legacy], &[&candidate("app", "same", original)], true)[0]
      .1,
    Approximate
  );
}
#[test]
fn a09_reciprocal_claims_and_app_boundaries() {
  use MatchQuality::*;
  let slot = node(0, "explorer", "Folder", None, 1.0);
  let other = node(1, "explorer", "Folder", None, 1.0);
  let a = candidate("explorer", "Folder", identity(1, 1, 1, None, None));
  let b = candidate("explorer", "Folder", identity(2, 1, 1, None, None));
  let unrelated =
    candidate("browser", "Folder", identity(3, 2, 1, None, None));
  assert_eq!(classify(&[&slot], &[], true), [(None, Missing)]);
  assert_eq!(classify(&[&slot], &[&unrelated], true), [(None, Missing)]);
  assert_eq!(
    classify(&[&slot], &[&a, &unrelated], false),
    [(Some(0), Approximate)]
  );
  assert_eq!(classify(&[&slot], &[&a, &b], true), [(None, Ambiguous)]);
  assert_eq!(
    classify(&[&slot, &other], &[&a], true),
    [(None, Ambiguous); 2]
  );
  assert_eq!(
    classify(&[&slot, &other], &[&b, &a], true),
    [(None, Ambiguous); 2]
  );
}
#[test]
fn a09_terminal_roles_and_gradual_projection() {
  use MatchQuality::*;
  let leaves = [
    node(
      0,
      "windowsterminal",
      "Console",
      Some(identity(40, 1, 2, None, Some(false))),
      0.25,
    ),
    node(
      1,
      "windowsterminal",
      "Console",
      Some(identity(41, 2, 2, None, Some(true))),
      0.75,
    ),
    node(
      2,
      "editor",
      "work",
      Some(identity(9, 8, 7, Some(6), None)),
      0.6,
    ),
    node(3, "explorer", "Folder", None, 1.0),
    node(4, "explorer", "Folder", None, 1.0),
  ];
  let live = [
    candidate(
      "windowsterminal",
      "Console",
      identity(55, 3, 4, None, Some(false)),
    ),
    candidate(
      "windowsterminal",
      "Loading",
      identity(60, 4, 4, None, Some(true)),
    ),
    candidate("editor", "work", identity(9, 8, 7, Some(6), None)),
    candidate("explorer", "Folder", identity(70, 10, 4, None, None)),
    candidate("explorer", "Folder", identity(71, 10, 4, None, None)),
  ];
  let expected =
    [&leaves[0], &leaves[1], &leaves[2], &leaves[3], &leaves[4]];
  let candidates = live.iter().collect::<Vec<_>>();
  let early = classify(&expected, &candidates, false);
  assert_eq!(
    early,
    [
      (Some(0), Approximate),
      (None, Missing),
      (Some(2), Verified),
      (None, Ambiguous),
      (None, Ambiguous)
    ]
  );
  let tree = vec![
    Node::Split {
      size: 0.4,
      direction: TilingDirection::Vertical,
      children: leaves[..2].to_vec(),
      focus_rank: 0,
    },
    leaves[2].clone(),
  ];
  let partial = project_nodes(&tree, &HashSet::from([0, 2]));
  assert!(
    matches!(&partial[0],Node::Split{size,direction:TilingDirection::Vertical,children,..}
    if (*size-0.4).abs()<0.0001 && matches!(children.as_slice(),[Node::Window{slot:0,size:Some(1.0),..}]))
  );
  let late = classify(&expected, &candidates, true);
  assert_eq!(late[1], (Some(1), Approximate));
  assert_eq!(project_nodes(&tree, &HashSet::from([0, 1, 2])), tree);
  assert!(
    project_nodes(&[leaves[3].clone()], &HashSet::from([0, 1, 2]))
      .is_empty()
  );
  assert!(
    project_nodes(&[leaves[4].clone()], &HashSet::from([0, 1, 2]))
      .is_empty()
  );
  assert!(!SnapshotState::after_apply(
    late.iter().all(|(_, q)| *q == Verified),
    false,
    false
  )
  .permits_autosave());
}
#[test]
fn a09_save_admission_and_verification_gate() {
  use SnapshotState::*;
  for status in [Restoring, Partial, Approximate, Failed] {
    let mut session = NativeSession {
      status,
      enabled: true,
      ..Default::default()
    };
    session.mark_dirty();
    assert!(session.dirty.is_none());
    session.shutdown();
    assert!(!session.active(false));
  }
  for status in [Idle, Verified, UserConfirmed] {
    assert!(status.permits_autosave());
  }
  assert_eq!(SnapshotState::after_apply(true, false, false), Verified);
  assert_eq!(SnapshotState::after_apply(false, false, false), Approximate);
  assert_eq!(SnapshotState::after_apply(true, true, false), Approximate);
  assert_eq!(SnapshotState::after_apply(true, false, true), Approximate);
}

#[tokio::test]
async fn a09_manual_commit_and_restart_keep_previous() -> Result<()> {
  let root = std::env::temp_dir()
    .join(format!("aurora-a09-test-{}", Uuid::new_v4()));
  let first: Session = serde_json::from_str(
    r#"{"version":1,"active":null,"workspaces":[]}"#,
  )?;
  storage::save(&root, &first, false)?;
  let mut session = NativeSession {
    enabled: true,
    ..Default::default()
  };
  session.begin(storage::load(&root)?.unwrap());
  assert!(session.check_save_admission().is_err());
  assert!(!session.status.permits_autosave());
  session.restore = None;
  session.status = SnapshotState::Partial;
  let mut candidate = first.clone();
  candidate.workspaces.push(SavedWorkspace {
    name: "2".into(),
    monitor: 0,
    displayed: true,
    direction: TilingDirection::Horizontal,
    children: vec![],
  });
  session.queue_save(root.clone(), candidate.clone(), true);
  assert!(session.check_save_admission().is_err());
  assert!(session.last_manual().is_none());
  tokio::time::timeout(Duration::from_secs(8), async {
    while !session.pending.as_ref().unwrap().is_finished() {
      tokio::task::yield_now().await;
    }
  })
  .await?;
  session.finish_save();
  assert_eq!(session.status, SnapshotState::UserConfirmed);
  assert!(session.last_manual().is_some());
  assert_eq!(storage::load(&root)?.unwrap().session, candidate);
  assert_eq!(
    serde_json::from_slice::<Session>(&std::fs::read(
      root.join("session.previous.json")
    )?)?,
    first
  );
  // Simulate a write failure after the placement was previously accepted.
  let timestamp = session.last_manual();
  session.queue_save(root.join("session.json"), first, true);
  tokio::time::timeout(Duration::from_secs(8), async {
    while !session.pending.as_ref().unwrap().is_finished() {
      tokio::task::yield_now().await;
    }
  })
  .await?;
  session.finish_save();
  assert_eq!(session.last_manual(), timestamp);
  assert_eq!(session.status, SnapshotState::Failed);
  session.shutdown();
  assert!(session.check_save_admission().is_err());
  assert_eq!(storage::load(&root)?.unwrap().session, candidate);
  std::fs::remove_dir_all(root)?;
  Ok(())
}

#[test]
#[ignore = "release microbenchmark with synthetic input and a private temporary directory"]
fn a09_benchmark() -> Result<()> {
  use std::hint::black_box;
  // The old title pass collected candidates and counted remaining saved
  // slots for each row. Both implementations consume pre-sampled metadata.
  fn old_title_pass(saved: &[&Node], live: &[&Candidate]) -> usize {
    let mut used = HashSet::new();
    let mut assigned = HashSet::new();
    for n in saved {
      let Node::Window {
        slot, app, title, ..
      } = n
      else {
        unreachable!()
      };
      let candidates: Vec<_> = live
        .iter()
        .enumerate()
        .filter(|(i, w)| {
          !used.contains(i) && w.app == *app && w.title == *title
        })
        .collect();
      let peers=saved.iter().filter(|n|matches!(n,Node::Window{slot,app:a,title:t,..} if a==app && t==title && !assigned.contains(slot))).count();
      if candidates.len() == 1 && peers == 1 {
        used.insert(candidates[0].0);
        assigned.insert(*slot);
      }
    }
    assigned.len()
  }
  for size in [5, 20, 100] {
    for duplicate in [false, true] {
      let title = |i: usize| {
        if duplicate {
          "same".into()
        } else {
          i.to_string()
        }
      };
      let nodes: Vec<_> = (0..size)
        .map(|i| node(i, "explorer", &title(i), None, 1.0 / (size as f32)))
        .collect();
      let live: Vec<_> = (0..size)
        .map(|i| {
          candidate(
            "explorer",
            &title(i),
            identity(i as i64 + 1, 1, 1, None, None),
          )
        })
        .collect();
      let slots: Vec<_> = nodes.iter().collect();
      let candidates: Vec<_> = live.iter().collect();
      let mut samples = [[0u128; 5]; 3];
      for round in 0..5 {
        for kind in 0..3 {
          let k = (round + kind) % 3;
          let t = Instant::now();
          for _ in 0..400 {
            match k {
              0 => {
                black_box(old_title_pass(
                  black_box(&slots),
                  black_box(&candidates),
                ));
              }
              1 => {
                black_box(classify(
                  black_box(&slots),
                  black_box(&candidates),
                  true,
                ));
              }
              _ => {
                black_box(project_nodes(
                  black_box(&nodes),
                  black_box(&HashSet::from([0, 2])),
                ));
              }
            }
          }
          samples[k][round] = t.elapsed().as_nanos() / 400;
        }
      }
      for s in &mut samples {
        s.sort_unstable();
      }
      println!("A09_BENCH windows={size} duplicate={duplicate} old_ns={} new_ns={} projection_ns={}",samples[0][2],samples[1][2],samples[2][2]);
    }
  }
  Ok(())
}

#[test]
fn a09_marker_is_scoped_to_an_owned_test_window() -> Result<()> {
  use windows::{
    core::w,
    Win32::{
      Foundation::{HINSTANCE, HWND},
      UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
      },
    },
  };
  let create = || unsafe {
    CreateWindowExW(
      WINDOW_EX_STYLE(0),
      w!("STATIC"),
      w!("A09 fixture"),
      WINDOW_STYLE(0),
      0,
      0,
      1,
      1,
      HWND::default(),
      None,
      HINSTANCE::default(),
      None,
    )
  };
  let old = create();
  assert_ne!(old.0, 0);
  let before = window_marker(old.0, false);
  let saved = window_marker(old.0, true);
  let reread = window_marker(old.0, false);
  unsafe { DestroyWindow(old) }?;
  let new = create();
  assert_ne!(new.0, 0);
  let unrelated = window_marker(new.0, false);
  unsafe { DestroyWindow(new) }?;
  assert_eq!(before, None);
  assert!(saved.is_some());
  assert_eq!(reread, saved);
  assert_eq!(unrelated, None);
  Ok(())
}

#[test]
#[ignore = "release storage benchmark writes only to a private temporary directory"]
fn a09_storage_benchmark() -> Result<()> {
  use std::{fs, io::Write};
  let dir = std::env::temp_dir()
    .join(format!("aurora-a09-test-{}", Uuid::new_v4()));
  fs::create_dir(&dir)?;
  let old = dir.join("baseline");
  fs::create_dir(&old)?;
  let current = dir.join("current");
  let snapshot = Session {
    version: 1,
    active: None,
    workspaces: vec![SavedWorkspace {
      name: "1".into(),
      displayed: true,
      monitor: 0,
      direction: TilingDirection::Horizontal,
      children: (0..100)
        .map(|i| node(i, "test", "title", None, 0.01))
        .collect(),
    }],
  };
  let legacy = || -> Result<()> {
    validate(&snapshot)?;
    let p = old.join("session.json");
    let temp = old.join("session.json.tmp");
    if p.exists() {
      fs::copy(&p, old.join("session.previous.json"))?;
    }
    let mut file = fs::File::create(&temp)?;
    serde_json::to_writer_pretty(&mut file, &snapshot)?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    drop(file);
    fs::rename(temp, p)?;
    Ok(())
  };
  legacy()?;
  storage::save(&current, &snapshot, false)?;
  let mut samples = [[0_u128; 11]; 2];
  for i in 0..11 {
    for j in 0..2 {
      let k = (i + j) % 2;
      let start = Instant::now();
      if k == 0 {
        legacy()?;
      } else {
        storage::save(&current, &snapshot, false)?;
      }
      samples[k][i] = start.elapsed().as_micros();
    }
  }
  for x in &mut samples {
    x.sort_unstable();
  }
  println!(
    "A09_STORAGE old_us={} new_us={} old_bytes={} new_bytes={}",
    samples[0][5],
    samples[1][5],
    fs::metadata(old.join("session.json"))?.len(),
    fs::metadata(current.join("session.json"))?.len()
  );
  fs::remove_dir_all(dir)?;
  Ok(())
}

#[test]
fn f05_failed_placement_remains_retryable() {
  let a = Uuid::new_v4();
  let b = Uuid::new_v4();
  let c = Uuid::new_v4();
  let mut applied = HashMap::new();
  let mut assignments = HashMap::from([(0, a), (1, b)]);
  record_placements(&mut applied, &assignments, HashMap::from([(0, a)]));
  assert_ne!(applied, assignments);
  assert!(!applied.contains_key(&1));
  record_placements(&mut applied, &assignments, HashMap::from([(1, b)]));
  assert_eq!(applied, assignments);
  assignments.insert(1, c);
  record_placements(&mut applied, &assignments, HashMap::new());
  assert_eq!(applied, HashMap::from([(0, a)]));
}
