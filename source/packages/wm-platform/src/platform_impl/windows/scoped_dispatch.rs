//! A scoped rendezvous for the existing borrowing `dispatch_sync` API.
//! Only an owned ticket goes into the process queue. Its permission to
//! access the caller's stack is revoked or joined on *every* exit path.
use std::{
  marker::PhantomData,
  ptr::NonNull,
  sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
  time::{Duration, Instant},
};

use crate::{Error, Result};

struct Call {
  frame: NonNull<()>,
  invoke: unsafe fn(NonNull<()>),
}

// SAFETY: the frame is an exclusively borrowed Option<F>, F: Send.
// Only the winner of Pending -> Running can consume it. Scope::drop
// waits for Finished before the caller may move or destroy the frame.
unsafe impl Send for Call {}

impl Call {
  fn new<F: FnOnce() + Send>(frame: &mut Option<F>) -> Self {
    Self {
      frame: NonNull::from(frame).cast(),
      invoke: Self::invoke::<F>,
    }
  }

  unsafe fn invoke<F: FnOnce()>(frame: NonNull<()>) {
    // SAFETY: paired with the concrete F at construction in dispatch.
    unsafe { frame.cast::<Option<F>>().as_mut().take().unwrap()() };
  }
}

enum Phase {
  Pending(Call),
  Running,
  Finished,
  Cancelled,
  TimedOut,
}

struct State {
  phase: Mutex<Phase>,
  changed: Condvar,
  deadline: Instant,
}

impl State {
  fn lock(&self) -> MutexGuard<'_, Phase> {
    self.phase.lock().unwrap_or_else(PoisonError::into_inner)
  }

  fn cancel_pending(&self) {
    let mut phase = self.lock();
    if matches!(*phase, Phase::Pending(_)) {
      *phase = Phase::Cancelled;
      self.changed.notify_all();
    }
  }

  fn join_or_cancel(&self) {
    let mut phase = self.lock();
    if matches!(*phase, Phase::Pending(_)) {
      *phase = Phase::Cancelled;
    }
    drop(
      self
        .changed
        .wait_while(phase, |phase| matches!(phase, Phase::Running))
        .unwrap_or_else(PoisonError::into_inner),
    );
  }

  fn wait(&self) -> Result<()> {
    let remaining =
      self.deadline.saturating_duration_since(Instant::now());
    let (mut phase, _) = self
      .changed
      .wait_timeout_while(self.lock(), remaining, |phase| {
        matches!(phase, Phase::Pending(_))
      })
      .unwrap_or_else(PoisonError::into_inner);
    if matches!(*phase, Phase::Pending(_)) {
      *phase = Phase::TimedOut;
    }
    let phase = self
      .changed
      .wait_while(phase, |p| matches!(p, Phase::Running))
      .unwrap_or_else(PoisonError::into_inner);
    match *phase {
      Phase::Finished => Ok(()),
      Phase::TimedOut => Err(Error::ChannelRecv(
        std::sync::mpsc::RecvTimeoutError::Timeout,
      )),
      Phase::Cancelled => Err(Error::EventLoopStopped),
      _ => unreachable!(),
    }
  }
}

// Private and never handed to user code, so the guard cannot be forgotten.
struct Scope<'frame> {
  state: Arc<State>,
  _frame: PhantomData<&'frame mut ()>,
}

impl<'frame> Scope<'frame> {
  fn new<F: Send + FnOnce()>(
    frame: &'frame mut Option<F>,
    timeout: Duration,
  ) -> Self {
    Self {
      state: Arc::new(State {
        phase: Mutex::new(Phase::Pending(Call::new(frame))),
        changed: Condvar::new(),
        deadline: Instant::now() + timeout,
      }),
      _frame: PhantomData,
    }
  }
}

impl Drop for Scope<'_> {
  fn drop(&mut self) {
    self.state.join_or_cancel();
  }
}

// Dropping an unpublished or still-queued ticket wakes the caller.
pub(crate) struct Ticket(Arc<State>);
impl Drop for Ticket {
  fn drop(&mut self) {
    self.0.cancel_pending();
  }
}

struct Running<'a>(&'a State);
impl Drop for Running<'_> {
  fn drop(&mut self) {
    *self.0.lock() = Phase::Finished;
    self.0.changed.notify_all();
  }
}

impl Ticket {
  pub(crate) fn cancel(&self) {
    self.0.cancel_pending();
  }

  pub(crate) fn run(self) {
    let call = {
      let mut phase = self.0.lock();
      if !matches!(*phase, Phase::Pending(_)) {
        return;
      }
      if Instant::now() >= self.0.deadline {
        *phase = Phase::TimedOut;
        self.0.changed.notify_all();
        return;
      }
      let Phase::Pending(call) =
        std::mem::replace(&mut *phase, Phase::Running)
      else {
        unreachable!()
      };
      call
    };
    let _running = Running(&self.0);
    // SAFETY: this ticket claimed the frame exactly once. Scope cannot
    // exit until _running drops, also on unwind. No lock spans user code.
    unsafe { (call.invoke)(call.frame) };
  }
}

pub(crate) fn dispatch<F, R>(
  f: F,
  timeout: Duration,
  enqueue: impl FnOnce(Ticket) -> Result<()>,
) -> Result<R>
where
  F: FnOnce() -> R + Send,
  R: Send,
{
  let mut result = None;
  let mut frame = Some(|| result = Some(f()));
  let scope = Scope::new(&mut frame, timeout);
  let ticket = Ticket(Arc::clone(&scope.state));
  enqueue(ticket)?;
  scope.state.wait()?;
  drop(scope);
  result
    .ok_or_else(|| Error::Thread("Dispatched callback panicked".into()))
}

#[cfg(all(test, target_os = "windows"))]
#[path = "a04_dispatcher_tests.rs"]
mod a04_dispatcher_tests;
