use std::{
  ffi::OsString,
  fs::File,
  mem::size_of,
  os::windows::{
    ffi::OsStringExt,
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
  },
  path::{Path, PathBuf},
};

use anyhow::{ensure, Context, Result};
use windows::{
  core::PWSTR,
  Win32::{
    Foundation::{
      LocalFree, ERROR_NO_TOKEN, FILETIME, HANDLE, HLOCAL, PSID,
      WAIT_OBJECT_0, WAIT_TIMEOUT,
    },
    Security::{
      Authorization::ConvertSidToStringSidW, GetTokenInformation,
      IsWellKnownSid, RevertToSelf, TokenElevation, TokenGroups,
      TokenIntegrityLevel, TokenIsAppContainer, TokenLogonSid,
      TokenRestrictedSids, TokenSessionId, TokenUIAccess, TokenUser,
      WinInteractiveSid, SID_AND_ATTRIBUTES, TOKEN_GROUPS,
      TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
      TOKEN_USER,
    },
    Storage::FileSystem::{
      GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    },
    System::{
      Pipes::{
        GetNamedPipeClientProcessId, GetNamedPipeServerProcessId,
        ImpersonateNamedPipeClient,
      },
      Threading::{
        GetCurrentProcess, GetCurrentThread, GetProcessTimes, OpenProcess,
        OpenProcessToken, OpenThreadToken, QueryFullProcessImageNameW,
        WaitForSingleObject, PROCESS_ACCESS_RIGHTS, PROCESS_NAME_WIN32,
      },
    },
  },
};

pub(crate) fn owned(h: HANDLE) -> OwnedHandle {
  // Callers transfer a successful owning Win32 handle, never a pseudo
  // handle.
  unsafe { OwnedHandle::from_raw_handle(h.0 as _) }
}
pub(crate) fn raw(h: &impl AsRawHandle) -> HANDLE {
  HANDLE(h.as_raw_handle() as _)
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Identity {
  pub(crate) user: String,
  pub(crate) logon: String,
  pub(crate) session: u32,
  pub(crate) integrity: u32,
  pub(crate) ui_access: bool,
  pub(crate) elevated: bool,
  restricted: bool,
  interactive: bool,
}
impl Identity {
  pub fn current() -> Result<Self> {
    Self::from_process(unsafe { GetCurrentProcess() })
  }
  fn from_process(process: HANDLE) -> Result<Self> {
    let mut h = HANDLE::default();
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut h) }?;
    Self::from_token(&owned(h))
  }
  fn from_token(h: &OwnedHandle) -> Result<Self> {
    // Kernel token structures include pointers into the output buffer.
    // Allocate pointer-aligned storage and retain it until SIDs are
    // copied.
    let data = |class: TOKEN_INFORMATION_CLASS,
                min: usize|
     -> Result<Vec<usize>> {
      let mut size = 0;
      let _ =
        unsafe { GetTokenInformation(raw(h), class, None, 0, &mut size) };
      ensure!(
        (min..=65536).contains(&(size as usize)),
        "Invalid token information length"
      );
      let mut buf =
        vec![0usize; (size as usize).div_ceil(size_of::<usize>())];
      unsafe {
        GetTokenInformation(
          raw(h),
          class,
          Some(buf.as_mut_ptr().cast()),
          size,
          &mut size,
        )
      }?;
      Ok(buf)
    };
    let sid = |sid: PSID| -> Result<String> {
      let mut s = PWSTR::null();
      unsafe { ConvertSidToStringSidW(sid, &mut s) }?;
      let result = unsafe { s.to_string() };
      unsafe {
        let _ = LocalFree(HLOCAL(s.0.cast()));
      }
      Ok(result?)
    };
    let user = data(TokenUser, size_of::<TOKEN_USER>())?;
    let logon = data(TokenLogonSid, size_of::<TOKEN_GROUPS>())?;
    let label =
      data(TokenIntegrityLevel, size_of::<TOKEN_MANDATORY_LABEL>())?;
    let groups = unsafe { &*logon.as_ptr().cast::<TOKEN_GROUPS>() };
    ensure!(
      groups.GroupCount == 1
        && groups.Groups[0].Attributes & 0xc0000000 == 0xc0000000,
      "Missing logon SID"
    );
    let il = sid(unsafe {
      (*label.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid
    })?;
    let number = |class| -> Result<u32> { Ok(data(class, 4)?[0] as u32) };
    let memberships = data(TokenGroups, size_of::<u32>())?;
    let count = memberships[0] as u32 as usize;
    let offset = std::mem::offset_of!(TOKEN_GROUPS, Groups);
    ensure!(
      offset
        + count
          .checked_mul(size_of::<SID_AND_ATTRIBUTES>())
          .context("Invalid group count")?
        <= std::mem::size_of_val(memberships.as_slice()),
      "Invalid group list"
    );
    let entries = unsafe {
      std::slice::from_raw_parts(
        memberships
          .as_ptr()
          .cast::<u8>()
          .add(offset)
          .cast::<SID_AND_ATTRIBUTES>(),
        count,
      )
    };
    let interactive = entries.iter().any(|entry| {
      entry.Attributes & 4 != 0
        && unsafe { IsWellKnownSid(entry.Sid, WinInteractiveSid) }
          .as_bool()
    });
    Ok(Self {
      interactive,
      user: sid(unsafe {
        (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid
      })?,
      logon: sid(groups.Groups[0].Sid)?,
      session: number(TokenSessionId)?,
      integrity: il
        .strip_prefix("S-1-16-")
        .context("Invalid integrity SID")?
        .parse()?,
      ui_access: number(TokenUIAccess)? != 0,
      elevated: number(TokenElevation)? != 0,
      restricted: number(TokenIsAppContainer)? != 0
        || number(TokenRestrictedSids)? != 0,
    })
  }
  pub(crate) fn permits(&self, peer: &Self) -> bool {
    self.interactive
      && peer.interactive
      && self.session != 0
      && self.session == peer.session
      && self.logon == peer.logon
      && self.user == peer.user
      && !peer.restricted
      && peer.integrity >= 0x2000
  }
  pub fn privileged(&self) -> bool {
    self.ui_access || self.elevated || self.integrity > 0x2000
  }
}

struct Revert;
impl Drop for Revert {
  fn drop(&mut self) {
    if unsafe { RevertToSelf() }.is_err() {
      std::process::abort();
    }
  }
}
fn effective_client(pipe: HANDLE) -> Result<Identity> {
  // RevertToSelf restores the process identity. Preserve an existing
  // caller's impersonation by refusing to replace it at all.
  let mut previous = HANDLE::default();
  match unsafe {
    OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut previous)
  } {
    Ok(()) => {
      drop(owned(previous));
      anyhow::bail!("IPC worker is already impersonating");
    }
    Err(e) if e == ERROR_NO_TOKEN.into() => {}
    Err(e) => return Err(e.into()),
  }
  // No await, user code, or commands on the impersonating thread.
  let token = {
    unsafe { ImpersonateNamedPipeClient(pipe) }?;
    let _restore = Revert;
    let mut h = HANDLE::default();
    unsafe {
      OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut h)
    }?;
    owned(h)
  };
  Identity::from_token(&token)
}

#[derive(Clone, Debug)]
pub(crate) struct ImageId {
  path: PathBuf,
  volume: u32,
  index: u64,
}
impl ImageId {
  pub(crate) fn of(path: &Path) -> Result<Self> {
    let f = File::open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    unsafe { GetFileInformationByHandle(raw(&f), &mut info) }?;
    ensure!(
      info.nFileIndexHigh != 0 || info.nFileIndexLow != 0,
      "Image file identity unavailable"
    );
    Ok(Self {
      path: path.to_owned(),
      volume: info.dwVolumeSerialNumber,
      index: (u64::from(info.nFileIndexHigh) << 32)
        | u64::from(info.nFileIndexLow),
    })
  }
  #[cfg(test)]
  pub(crate) fn invalidate_test_anchor(&mut self) {
    self.index ^= 1;
  }
  fn path_bytes(path: &Path) -> &[u8] {
    let bytes = path.as_os_str().as_encoded_bytes();
    bytes.strip_prefix(br"\\?\").unwrap_or(bytes)
  }
  pub(crate) fn matches(&self, actual: &Path) -> bool {
    Self::path_bytes(&self.path) == Self::path_bytes(actual)
      && Self::of(&self.path)
        .is_ok_and(|id| id.volume == self.volume && id.index == self.index)
  }
}

#[derive(Debug)]
pub struct PeerProcess {
  handle: OwnedHandle,
  pub pid: u32,
  pub(crate) identity: Identity,
  pub(crate) image: PathBuf,
}
impl PeerProcess {
  /// Win32 process creation FILETIME, not a wall-clock estimate.
  fn creation_time_for(handle: HANDLE) -> Result<u64> {
    let (mut created, mut exited, mut kernel, mut user) = (
      FILETIME::default(),
      FILETIME::default(),
      FILETIME::default(),
      FILETIME::default(),
    );
    unsafe {
      GetProcessTimes(
        handle,
        &mut created,
        &mut exited,
        &mut kernel,
        &mut user,
      )
    }?;
    Ok(
      u64::from(created.dwLowDateTime)
        | (u64::from(created.dwHighDateTime) << 32),
    )
  }
  pub fn current_creation_time() -> Result<u64> {
    Self::creation_time_for(unsafe { GetCurrentProcess() })
  }
  pub fn creation_time(&self) -> Result<u64> {
    Self::creation_time_for(raw(&self.handle))
  }
  pub(crate) fn inspect(
    pipe: HANDLE,
    server: bool,
    local: &Identity,
  ) -> Result<Self> {
    let pipe_pid = || -> Result<u32> {
      let mut pid = 0;
      unsafe {
        if server {
          GetNamedPipeServerProcessId(pipe, &mut pid)
        } else {
          GetNamedPipeClientProcessId(pipe, &mut pid)
        }
      }?;
      Ok(pid)
    };
    let pid = pipe_pid()?;
    let handle = owned(unsafe {
      OpenProcess(PROCESS_ACCESS_RIGHTS(0x101000), false, pid)
    }?);
    let identity = Identity::from_process(raw(&handle))?;
    ensure!(local.permits(&identity),"IPC peer token denied (interactive={}, nonzero_session={}, medium_or_higher={}, restricted={}, same_logon={})",identity.interactive,identity.session!=0,identity.integrity>=0x2000,identity.restricted,local.logon==identity.logon);
    if !server {
      ensure!(
        identity == effective_client(pipe)?,
        "IPC effective token mismatch"
      );
    }
    let mut buf = vec![0u16; 32768];
    let mut len = u32::try_from(buf.len())?;
    unsafe {
      QueryFullProcessImageNameW(
        raw(&handle),
        PROCESS_NAME_WIN32,
        PWSTR(buf.as_mut_ptr()),
        &mut len,
      )
    }?;
    let path = OsString::from_wide(&buf[..len as usize]);
    // Never open a path supplied by an unknown peer (it can reside on a
    // network share).
    let image = PathBuf::from(path);
    let peer = Self {
      handle,
      pid,
      identity,
      image,
    };
    ensure!(pipe_pid()? == pid && !peer.exited()?, "IPC peer changed");
    Ok(peer)
  }
  pub fn exited(&self) -> Result<bool> {
    match unsafe { WaitForSingleObject(raw(&self.handle), 0) } {
      WAIT_TIMEOUT => Ok(false),
      WAIT_OBJECT_0 => Ok(true),
      _ => anyhow::bail!("Cannot query IPC process lifetime"),
    }
  }
  pub fn wait_for_exit(&self) -> Result<()> {
    ensure!(
      unsafe { WaitForSingleObject(raw(&self.handle), u32::MAX) }
        == WAIT_OBJECT_0,
      "Process wait failed"
    );
    Ok(())
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  #[test]
  fn phase1c_process_creation_time_matches_opened_handle() -> Result<()> {
    let current = PeerProcess::current_creation_time()?;
    let handle = owned(unsafe {
      OpenProcess(
        PROCESS_ACCESS_RIGHTS(0x101000),
        false,
        std::process::id(),
      )
    }?);
    assert_ne!(current, 0);
    assert_eq!(current, PeerProcess::creation_time_for(raw(&handle))?);
    Ok(())
  }
  #[test]
  fn a03_identity_policy_denies_each_mismatch() -> Result<()> {
    let mut local = Identity::current()?;
    local.session = 1;
    local.interactive = true;
    local.restricted = false;
    local.integrity = 0x2000;
    assert!(local.permits(&local));
    for change in [
      (|i: &mut Identity| i.session += 1) as fn(&mut Identity),
      |i| i.logon.push('x'),
      |i| i.user.push('x'),
      |i| i.integrity = 0x1000,
      |i| i.restricted = true,
      |i| i.interactive = false,
    ] {
      let mut peer = local.clone();
      change(&mut peer);
      assert!(!local.permits(&peer));
    }
    Ok(())
  }
}
