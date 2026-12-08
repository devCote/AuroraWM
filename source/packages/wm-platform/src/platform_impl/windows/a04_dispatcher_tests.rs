use std::{
  panic::{catch_unwind, AssertUnwindSafe},
  sync::mpsc,
  sync::Arc,
  thread,
};

use super::super::dispatch_queue::{DispatchQueue, Task};
use super::{dispatch, Duration, Error, Ticket};

const LIMIT: Duration = Duration::from_secs(5);

#[test]
fn a04_scoped_synchronous_result_may_borrow_from_the_caller() {
  let text = String::from("borrowed result");
  let (tx, rx) = mpsc::channel::<Ticket>();
  thread::scope(|s| {
    s.spawn(move || rx.recv_timeout(LIMIT).unwrap().run());
    let result = dispatch(
      || text.as_str(),
      LIMIT,
      |task| {
        tx.send(task).unwrap();
        Ok(())
      },
    )
    .unwrap();
    assert_eq!(result.as_ptr(), text.as_ptr());
  });
}

#[test]
fn a04_scoped_timeout_revokes_ticket_before_late_delivery() {
  let mut touched = 0;
  let mut delayed = None;
  let result = dispatch(
    || touched += 1,
    Duration::ZERO,
    |task| {
      delayed = Some(task);
      Ok(())
    },
  );
  assert!(matches!(
    result,
    Err(Error::ChannelRecv(mpsc::RecvTimeoutError::Timeout))
  ));
  delayed.unwrap().run();
  assert_eq!(touched, 0);
}

#[test]
fn a04_scoped_expired_ticket_cannot_start_even_before_waiter_observes_timeout(
) {
  let result = dispatch(
    || panic!("expired task started"),
    Duration::ZERO,
    |task| {
      task.run();
      Ok(())
    },
  );
  assert!(matches!(
    result,
    Err(Error::ChannelRecv(mpsc::RecvTimeoutError::Timeout))
  ));
}

#[test]
fn a04_scoped_claimed_call_joins_even_with_an_expired_wait_deadline() {
  // The worker has positively claimed the scope before the waiter's
  // budget expires. It cannot finish until the supervisor releases it.
  let (started, running) = mpsc::channel();
  let (release, released) = mpsc::channel();
  let (done, finished) = mpsc::channel();
  let timeout = Duration::from_secs(1);
  thread::scope(|s| {
    let caller = s.spawn(move || {
      let mut local = 1;
      let slot = &mut local;
      dispatch(
        move || {
          started.send(()).unwrap();
          released.recv_timeout(LIMIT).unwrap();
          *slot = 42;
        },
        timeout,
        |task| {
          s.spawn(move || task.run());
          Ok(())
        },
      )
      .unwrap();
      done.send(local).unwrap();
    });
    running.recv_timeout(LIMIT).unwrap();
    assert_eq!(
      finished.recv_timeout(timeout),
      Err(mpsc::RecvTimeoutError::Timeout)
    );
    release.send(()).unwrap();
    assert_eq!(finished.recv_timeout(LIMIT).unwrap(), 42);
    caller.join().unwrap();
  });
}

#[test]
fn a04_scoped_closing_queue_wakes_caller_and_preserves_borrow() {
  let q = DispatchQueue::new(Arc::default());
  let (tx, rx) = mpsc::channel();
  thread::scope(|s| {
    let q = &q;
    let caller = s.spawn(move || {
      let mut local = 0;
      let result = dispatch(
        || local += 1,
        LIMIT,
        |task| {
          q.push(Task::Scoped(task), || Ok(()))?;
          tx.send(()).unwrap();
          Ok(())
        },
      );
      assert!(matches!(result, Err(Error::EventLoopStopped)));
      assert_eq!(local, 0);
    });
    rx.recv_timeout(LIMIT).unwrap();
    q.close(|| Ok(())).unwrap();
    caller.join().unwrap();
  });
}

#[test]
fn a04_scoped_delivery_error_and_caller_unwind_revoke_retained_tickets() {
  let mut local = 0;
  let mut held = None;
  let result = dispatch(
    || local += 1,
    LIMIT,
    |task| {
      held = Some(task);
      Err(Error::ChannelSend)
    },
  );
  assert!(matches!(result, Err(Error::ChannelSend)));
  held.take().unwrap().run();
  assert!(catch_unwind(AssertUnwindSafe(|| {
    let _ = dispatch(
      || local += 1,
      LIMIT,
      |task| -> crate::Result<()> {
        held = Some(task);
        panic!("test caller abandoned dispatch");
      },
    );
  }))
  .is_err());
  held.unwrap().run();
  assert_eq!(local, 0);
}

#[test]
fn a04_scoped_caller_unwind_joins_an_already_running_borrow() {
  let (revoke, revoking) = mpsc::channel();
  let (release, gate) = mpsc::channel();
  thread::scope(|s| {
    let caller = s.spawn(move || {
      let mut local = 0;
      let slot = &mut local;
      let (started, running) = mpsc::channel();
      let result = catch_unwind(AssertUnwindSafe(|| {
        let _ = dispatch(
          move || {
            started.send(()).unwrap();
            gate.recv_timeout(LIMIT).unwrap();
            *slot = 44;
          },
          LIMIT,
          |ticket| -> crate::Result<()> {
            s.spawn(move || ticket.run());
            running.recv_timeout(LIMIT).unwrap();
            revoke.send(()).unwrap();
            panic!("test abandoning a claimed ticket");
          },
        );
      }));
      assert!(result.is_err());
      assert_eq!(local, 44);
    });
    revoking.recv_timeout(LIMIT).unwrap();
    release.send(()).unwrap();
    caller.join().unwrap();
  });
}
