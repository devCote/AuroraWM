use std::sync::{atomic::AtomicUsize, Barrier};
use std::thread;

use super::{Arc, DispatchQueue, Error, Mutex, Ordering};

fn queue() -> Arc<DispatchQueue> {
  Arc::new(DispatchQueue::new(Arc::default()))
}

struct CountDrop(Arc<AtomicUsize>);
impl Drop for CountDrop {
  fn drop(&mut self) {
    self.0.fetch_add(1, Ordering::Relaxed);
  }
}

#[test]
fn a04_queue_fifo_each_wake_claims_one_and_empty_wakes_do_nothing() {
  let q = queue();
  let order = Arc::new(Mutex::new(Vec::new()));
  let drops = Arc::<AtomicUsize>::default();
  assert!(q.take().is_none());
  for id in 0..4 {
    let output = order.clone();
    let guard = CountDrop(drops.clone());
    q.push_async(
      Box::new(move || {
        output.lock().unwrap().push(id);
        drop(guard);
      }),
      || Ok(()),
    )
    .unwrap();
  }
  for id in 0..4 {
    q.take().unwrap().run();
    assert_eq!(drops.load(Ordering::Relaxed), id + 1);
  }
  assert!(q.take().is_none());
  assert!(q.take().is_none());
  assert_eq!(*order.lock().unwrap(), [0, 1, 2, 3]);
}

#[test]
fn a04_queue_failing_post_never_publishes_to_a_competing_wake() {
  let q = queue();
  let drops = Arc::<AtomicUsize>::default();
  let guard = CountDrop(drops.clone());
  let barrier = Barrier::new(2);
  thread::scope(|s| {
    let consumer = s.spawn(|| {
      barrier.wait();
      assert!(q.take().is_none());
    });
    assert!(q
      .push_async(
        Box::new(move || {
          drop(guard);
          panic!("ran rejected task")
        }),
        || {
          barrier.wait();
          Err(Error::ChannelSend)
        }
      )
      .is_err());
    consumer.join().unwrap();
  });
  assert_eq!(drops.load(Ordering::Relaxed), 1);
}

#[test]
fn a04_queue_failed_stop_retries_and_repeated_close_does_not_post() {
  let q = queue();
  let drops = Arc::<AtomicUsize>::default();
  let guard = CountDrop(drops.clone());
  q.push_async(Box::new(move || drop(guard)), || Ok(()))
    .unwrap();
  assert!(q.close(|| Err(Error::ChannelSend)).is_err());
  assert!(!q.is_closed());
  assert_eq!(drops.load(Ordering::Relaxed), 0);
  q.close(|| Ok(())).unwrap();
  q.close(|| panic!("second stop posted")).unwrap();
  assert!(q.take().is_none());
  assert!(matches!(
    q.push_async(Box::new(|| {}), || panic!("posted after close")),
    Err(Error::EventLoopStopped)
  ));
  assert_eq!(drops.load(Ordering::Relaxed), 0);
  q.finish_on_owner();
  assert_eq!(drops.load(Ordering::Relaxed), 1);
}

#[test]
fn a04_queue_multiple_producers_keep_per_sender_order_without_lost_work() {
  let q = queue();
  let output = Arc::new(Mutex::new(Vec::new()));
  let posts = AtomicUsize::default();
  let barrier = Barrier::new(4);
  thread::scope(|s| {
    for producer in 0..4 {
      let q = &q;
      let output = &output;
      let posts = &posts;
      let barrier = &barrier;
      s.spawn(move || {
        barrier.wait();
        for index in 0..80 {
          let output = output.clone();
          q.push_async(
            Box::new(move || {
              output.lock().unwrap().push((producer, index));
            }),
            || {
              posts.fetch_add(1, Ordering::Relaxed);
              Ok(())
            },
          )
          .unwrap();
        }
      });
    }
  });
  for _ in 0..posts.load(Ordering::Relaxed) {
    q.take().unwrap().run();
  }
  assert!(q.take().is_none());
  let output = output.lock().unwrap();
  assert_eq!(output.len(), 320);
  for producer in 0..4 {
    assert!(output
      .iter()
      .filter(|(p, _)| *p == producer)
      .map(|(_, i)| *i)
      .eq(0..80));
  }
}

#[test]
fn a04_queue_concurrent_close_and_admission_drop_every_capture_once() {
  let q = queue();
  let drops = Arc::<AtomicUsize>::default();
  let barrier = Barrier::new(9);
  thread::scope(|s| {
    for _ in 0..8 {
      let guard = CountDrop(drops.clone());
      let barrier = &barrier;
      let q = &q;
      s.spawn(move || {
        barrier.wait();
        let result =
          q.push_async(Box::new(move || drop(guard)), || Ok(()));
        assert!(matches!(result, Ok(()) | Err(Error::EventLoopStopped)));
      });
    }
    barrier.wait();
    q.close(|| Ok(())).unwrap();
  });
  q.finish_on_owner();
  assert_eq!(drops.load(Ordering::Relaxed), 8);
  assert!(q.take().is_none());
}

#[test]
fn a04_queue_callback_and_cancelled_capture_can_reenter_queue() {
  struct OnDrop(Arc<DispatchQueue>);
  impl Drop for OnDrop {
    fn drop(&mut self) {
      assert!(self.0.take().is_none());
    }
  }
  let q = queue();
  let producer = q.clone();
  let guard = OnDrop(q.clone());
  q.push_async(
    Box::new(move || {
      producer
        .push_async(Box::new(move || drop(guard)), || Ok(()))
        .unwrap();
    }),
    || Ok(()),
  )
  .unwrap();
  q.take().unwrap().run();
  q.finish_on_owner();
}

#[test]
fn a04_queue_successful_post_covers_concurrent_take() {
  let q = queue();
  let runs = Arc::<AtomicUsize>::default();
  let counter = runs.clone();
  let rendezvous = Barrier::new(2);
  thread::scope(|s| {
    s.spawn(|| {
      rendezvous.wait();
      q.take().unwrap().run();
    });
    q.push_async(
      Box::new(move || {
        counter.fetch_add(1, Ordering::Relaxed);
      }),
      || {
        rendezvous.wait();
        Ok(())
      },
    )
    .unwrap();
  });
  assert_eq!(runs.load(Ordering::Relaxed), 1);
  assert!(q.take().is_none());
}
