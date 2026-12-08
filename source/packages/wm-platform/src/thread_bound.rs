use core::{fmt, mem::ManuallyDrop};
use std::thread::ThreadId;

use crate::Dispatcher;

/// Binds a value to the current event loop thread.
///
/// `ThreadBound<T>` wraps a value created on an event loop thread and
/// guarantees that all access and destruction of that value happens on
/// the same thread, using the provided [`Dispatcher`]. This allows the
/// wrapper to be used across threads (`Send + Sync`) even when `T` itself
/// is not thread-safe.
///
/// Inspired by:
/// - `threadbound::ThreadBound` <https://github.com/dtolnay/threadbound>
/// - `dispatch2::MainThreadBound` <https://github.com/madsmtm/objc2/tree/main/crates/dispatch2>
///
/// This wrapper deliberately does not implement Clone. Share the wrapper
/// with Arc when shared ownership is required.
///
/// ```compile_fail
/// fn require_clone<T: Clone>() {}
/// require_clone::<wm_platform::ThreadBound<std::rc::Rc<()>>>();
/// ```
///
/// NOTE: Dropping the wrapper schedules the inner value to be dropped on
/// the event loop thread. If the event loop has already stopped, the drop
/// is skipped to avoid running `T`'s destructor on the wrong thread,
/// potentially leaking the value.
///
/// # Example usage
///
/// ```no_run
/// use wm_platform::{EventLoop, Dispatcher, ThreadBound};
///
/// # fn main() -> wm_platform::Result<()> {
/// let (event_loop, dispatcher) = EventLoop::new()?;
///
/// // Create the value on the event loop thread.
/// let bound = dispatcher.dispatch_sync(|| {
///   ThreadBound::new(String::from("hello"), dispatcher.clone())
/// })?;
///
/// // Access from any thread via the dispatcher.
/// let len = bound.with(|s| s.len())?;
/// assert_eq!(len, 5);
///
/// // Direct access only works on the original thread.
/// assert!(bound.get_ref().is_ok());
///
/// drop(bound); // Drop is scheduled on the event loop thread.
/// # Ok(()) }
/// ```
pub struct ThreadBound<T> {
  value: Option<ManuallyDrop<T>>,
  thread_id: ThreadId,
  dispatcher: Dispatcher,
}

// SAFETY: Access to the inner value is only exposed on the event loop
// thread.
unsafe impl<T> Send for ThreadBound<T> {}
unsafe impl<T> Sync for ThreadBound<T> {}

impl<T> ThreadBound<T> {
  /// Binds a value to the current event loop thread.
  ///
  /// # Panics
  ///
  /// Panics if `dispatcher` is not tied to an event loop running on the
  /// current thread.
  #[inline]
  pub fn new(inner: T, dispatcher: Dispatcher) -> Self {
    let thread_id = std::thread::current().id();

    // Ensure the dispatcher is tied to the same thread.
    assert_eq!(thread_id, dispatcher.thread_id());

    Self {
      value: Some(ManuallyDrop::new(inner)),
      thread_id,
      dispatcher,
    }
  }

  /// Returns `Ok(&T)` if called on the event loop thread.
  ///
  /// # Errors
  ///
  /// Returns `Error::NotMainThread` if called from a different thread.
  #[inline]
  pub fn get_ref(&self) -> crate::Result<&T> {
    if self.is_event_loop_thread() {
      self.value.as_deref().ok_or(crate::Error::EventLoopStopped)
    } else {
      Err(crate::Error::NotMainThread)
    }
  }

  /// Returns `Ok(&mut T)` if called on the event loop thread.
  ///
  /// # Errors
  ///
  /// Returns `Error::NotMainThread` if called from a different thread.
  #[inline]
  pub fn get_mut(&mut self) -> crate::Result<&mut T> {
    if self.is_event_loop_thread() {
      self
        .value
        .as_deref_mut()
        .ok_or(crate::Error::EventLoopStopped)
    } else {
      Err(crate::Error::NotMainThread)
    }
  }

  /// Consumes the wrapper and returns `Ok(T)` if called on the event loop
  /// thread.
  ///
  /// # Errors
  ///
  /// Returns `Error::NotMainThread` if called from a different thread.
  /// As this consumes the wrapper, the error path attempts owner-side
  /// cleanup.
  #[inline]
  pub fn into_inner(mut self) -> crate::Result<T> {
    if !self.is_event_loop_thread() {
      return Err(crate::Error::NotMainThread);
    }
    // Leave an empty wrapper; its normal destructor releases Dispatcher.
    self
      .value
      .take()
      .map(ManuallyDrop::into_inner)
      .ok_or(crate::Error::EventLoopStopped)
  }

  /// Release the value on its owner thread. If dispatch fails before it
  /// starts, the value remains available for an explicit retry.
  /// Call before stopping the event loop for deterministic cleanup.
  pub fn close(&mut self) -> crate::Result<()> {
    if self.value.is_none() {
      return Ok(());
    }
    if self.is_event_loop_thread() {
      self.drop_on_owner();
      return Ok(());
    }
    let dispatcher = self.dispatcher.clone();
    dispatcher.dispatch_sync(|| self.drop_on_owner())
  }

  fn drop_on_owner(&mut self) {
    assert!(self.is_event_loop_thread());
    // Take before running the destructor, including if it panics.
    if let Some(value) = self.value.take() {
      drop(ManuallyDrop::into_inner(value));
    }
  }

  /// Execute a closure with `&T` on the event loop thread.
  ///
  /// Runs synchronously and returns the closure's result.
  #[inline]
  pub fn with<F, R>(&self, f: F) -> crate::Result<R>
  where
    F: Send + FnOnce(&T) -> R,
    R: Send,
  {
    if self.is_event_loop_thread() {
      return self.get_ref().map(f);
    }
    self.dispatcher.dispatch_sync(|| self.get_ref().map(f))?
  }

  /// Execute a closure with `&mut T` on the event loop thread.
  ///
  /// Runs synchronously and returns the closure's result.
  #[inline]
  pub fn with_mut<F, R>(&mut self, f: F) -> crate::Result<R>
  where
    F: Send + FnOnce(&mut T) -> R,
    R: Send,
  {
    if self.is_event_loop_thread() {
      return self.get_mut().map(f);
    }
    let dispatcher = self.dispatcher.clone();
    dispatcher.dispatch_sync(|| self.get_mut().map(f))?
  }

  /// Returns `true` if called on the event loop thread.
  #[inline]
  #[must_use]
  pub fn is_event_loop_thread(&self) -> bool {
    std::thread::current().id() == self.thread_id
  }
}

impl<T> fmt::Debug for ThreadBound<T> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("ThreadBound").finish_non_exhaustive()
  }
}

impl<T> Drop for ThreadBound<T> {
  fn drop(&mut self) {
    if !core::mem::needs_drop::<T>() {
      return;
    }
    if let Err(err) = self.close() {
      // A stopped owner cannot safely destroy a thread-affine value. The
      // ManuallyDrop payload is intentionally retained, never dropped
      // here.
      tracing::warn!("ThreadBound owner cleanup unavailable: {err}");
    }
  }
}
