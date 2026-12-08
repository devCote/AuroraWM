use super::{
  identity::{owned, raw, Identity, ImageId, PeerProcess},
  protocol,
};
use anyhow::{ensure, Context, Result};
use std::{
  fs::OpenOptions,
  os::windows::{
    fs::OpenOptionsExt,
    io::{IntoRawHandle, OwnedHandle},
  },
  path::Path,
  sync::{
    atomic::{AtomicU32, Ordering},
    Arc,
  },
};
use tokio::{
  io::{AsyncReadExt, AsyncWriteExt},
  net::windows::named_pipe::{
    NamedPipeClient, NamedPipeServer, ServerOptions,
  },
  time::timeout,
};
use uuid::Uuid;
use windows::{
  core::HSTRING,
  Win32::{
    Foundation::{
      GetLastError, LocalFree, SetLastError, ERROR_ALREADY_EXISTS,
      ERROR_SUCCESS, HLOCAL, INVALID_HANDLE_VALUE,
    },
    Security::{
      Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
      },
      PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
    },
    System::Memory::{
      CreateFileMappingW, MapViewOfFile, OpenFileMappingW,
      UnmapViewOfFile, FILE_MAP_READ, FILE_MAP_WRITE,
      MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
    },
  },
};
pub const SLOTS: usize = 8;
const CELL_BYTES: usize = SLOTS * size_of::<AtomicU32>();
const ACCESS: u32 = 0x100083; // FILE_READ_ATTRIBUTES | SYNCHRONIZE | FILE_READ_DATA | FILE_WRITE_DATA
const OVERLAPPED: u32 = 0x40000000;
const IDENTIFY: u32 = 0x00110000; // SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
  Public,
  Watcher,
  Read,
  Control,
}

struct Descriptor(PSECURITY_DESCRIPTOR);
impl Descriptor {
  fn new(logon: &str, mask: u32) -> Result<Self> {
    let sddl = HSTRING::from(format!(
      "D:P(A;;RC;;;OW)(A;;0x{mask:x};;;{logon})S:(ML;;NW;;;ME)"
    ));
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
      ConvertStringSecurityDescriptorToSecurityDescriptorW(
        &sddl,
        SDDL_REVISION_1,
        &mut sd,
        None,
      )
    }?;
    Ok(Self(sd))
  }
  fn attrs(&self) -> SECURITY_ATTRIBUTES {
    SECURITY_ATTRIBUTES {
      nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
      lpSecurityDescriptor: self.0 .0,
      bInheritHandle: false.into(),
    }
  }
}
impl Drop for Descriptor {
  fn drop(&mut self) {
    unsafe {
      let _ = LocalFree(HLOCAL(self.0 .0));
    }
  }
}

struct Directory {
  _handle: OwnedHandle,
  view: MEMORY_MAPPED_VIEW_ADDRESS,
}
// Only aligned AtomicU32 cells are accessed. The mapped region stays
// alive until the last owner drops; client mappings are read-only.
unsafe impl Send for Directory {}
unsafe impl Sync for Directory {}
impl Directory {
  fn open(ep: &Endpoint, publish: bool) -> Result<Self> {
    let name = HSTRING::from(format!("Local\\{}.directory", ep.prefix));
    let h = if publish {
      let sd = Descriptor::new(&ep.local.logon, FILE_MAP_READ.0)?;
      let attrs = sd.attrs();
      unsafe { SetLastError(ERROR_SUCCESS) };
      let h = unsafe {
        CreateFileMappingW(
          INVALID_HANDLE_VALUE,
          Some(&attrs),
          PAGE_READWRITE,
          0,
          CELL_BYTES as u32,
          &name,
        )
      }?;
      let existed =
        unsafe { GetLastError() } == Err(ERROR_ALREADY_EXISTS.into());
      let h = owned(h);
      ensure!(!existed, "IPC directory already exists");
      h
    } else {
      owned(unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, &name) }?)
    };
    let view = unsafe {
      MapViewOfFile(
        raw(&h),
        if publish {
          FILE_MAP_WRITE
        } else {
          FILE_MAP_READ
        },
        0,
        0,
        CELL_BYTES,
      )
    };
    ensure!(!view.Value.is_null(), "Could not map IPC directory");
    Ok(Self { _handle: h, view })
  }
  fn cell(&self, index: usize) -> &AtomicU32 {
    assert!(index < SLOTS);
    unsafe { &*self.view.Value.cast::<AtomicU32>().add(index) }
  }
}
impl Drop for Directory {
  fn drop(&mut self) {
    unsafe {
      let _ = UnmapViewOfFile(self.view);
    }
  }
}

#[derive(Clone)]
pub struct Endpoint {
  prefix: String,
  local: Identity,
  server_image: ImageId,
  cli_image: Option<ImageId>,
  watcher_image: Option<ImageId>,
}
impl Endpoint {
  pub fn installed() -> Result<Self> {
    let exe = std::env::current_exe()?;
    let dir = exe.parent().context("Missing installation directory")?;
    Self::for_installation(dir)
  }
  pub fn for_installation(dir: &Path) -> Result<Self> {
    ensure!(dir.is_absolute(), "Installation path must be absolute");
    let local = Identity::current()?;
    ensure!(
      local.permits(&local),
      "IPC requires an unrestricted interactive Windows logon"
    );
    Ok(Self {
      prefix: format!(
        "GlazeWM.Ultra.v1.{}.{}",
        local.session, local.logon
      ),
      local,
      server_image: ImageId::of(&dir.join("glazewm.exe"))?,
      cli_image: ImageId::of(&dir.join("glazewm-cli.exe")).ok(),
      watcher_image: ImageId::of(&dir.join("glazewm-watcher.exe")).ok(),
    })
  }
  /// A private namespace for harnesses. Can never select an installed WM.
  pub fn isolated() -> Result<Self> {
    Self::isolated_pair(Uuid::new_v4())
  }
  /// Shared only by explicitly paired QA processes in a test namespace.
  pub fn isolated_pair(id: Uuid) -> Result<Self> {
    let local = Identity::current()?;
    let image = ImageId::of(&std::env::current_exe()?)?;
    Ok(Self {
      prefix: format!("GlazeWM.Test.{id}"),
      local,
      server_image: image,
      cli_image: None,
      watcher_image: None,
    })
  }
  fn pipe(&self, i: usize, generation: u32) -> String {
    format!(r"\\.\pipe\{}.{i}.{generation:08x}", self.prefix)
  }
  pub async fn connect(
    &self,
  ) -> Result<(NamedPipeClient, Arc<PeerProcess>)> {
    let directory =
      Directory::open(self, false).context("read IPC directory")?;
    let current = std::env::current_exe()?;
    let watcher = self
      .watcher_image
      .as_ref()
      .is_some_and(|image| image.matches(&current));
    let indices = if watcher { 0..1 } else { 1..SLOTS };
    for index in indices {
      let generation = directory.cell(index).load(Ordering::Acquire);
      if generation == 0 {
        continue;
      }
      let file = match OpenOptions::new()
        .access_mode(ACCESS)
        .share_mode(0)
        .custom_flags(OVERLAPPED)
        .security_qos_flags(IDENTIFY)
        .open(self.pipe(index, generation))
      {
        Ok(f) => f,
        Err(e) if matches!(e.raw_os_error(), Some(2 | 231)) => continue,
        Err(e) => {
          return Err(anyhow::Error::from(e).context("open IPC slot"))
        }
      };
      let mut pipe = unsafe {
        NamedPipeClient::from_raw_handle(file.into_raw_handle())
      }
      .context("register IPC handle with IOCP")?;
      let peer = PeerProcess::inspect(raw(&pipe), true, &self.local)
        .context("inspect server process")?;
      ensure!(
        self.server_image.matches(&peer.image),
        "Unexpected IPC server image"
      );
      let hello = protocol::hello();
      timeout(protocol::DEADLINE, async {
        pipe.write_all(&hello).await?;
        let mut reply = [0; protocol::HELLO_SIZE];
        pipe.read_exact(&mut reply).await?;
        ensure!(
          reply == hello && !peer.exited()?,
          "IPC handshake rejected"
        );
        Ok::<_, anyhow::Error>(())
      })
      .await??;
      return Ok((pipe, Arc::new(peer)));
    }
    anyhow::bail!("IPC unavailable or all connections busy")
  }
  pub async fn admit(
    &self,
    pipe: &mut NamedPipeServer,
  ) -> Result<(Access, PeerProcess)> {
    let mut hello = [0; protocol::HELLO_SIZE];
    timeout(protocol::DEADLINE, pipe.read_exact(&mut hello)).await??;
    let peer = PeerProcess::inspect(raw(pipe), false, &self.local)?;
    protocol::check_hello(&hello)?;
    let access = self.access(&peer);
    timeout(protocol::DEADLINE, pipe.write_all(&hello)).await??;
    Ok((access, peer))
  }
  fn access(&self, peer: &PeerProcess) -> Access {
    if self
      .watcher_image
      .as_ref()
      .is_some_and(|image| image.matches(&peer.image))
    {
      Access::Watcher
    } else if self.server_image.matches(&peer.image)
      || self
        .cli_image
        .as_ref()
        .is_some_and(|image| image.matches(&peer.image))
    {
      if self.local.privileged()
        || self.local.integrity != peer.identity.integrity
      {
        Access::Read
      } else {
        Access::Control
      }
    } else {
      Access::Public
    }
  }
}

pub struct Listener {
  endpoint: Arc<Endpoint>,
  directory: Arc<Directory>,
  index: usize,
  generation: u32,
}
impl Listener {
  /// Reserve all names before exposing the server to the WM startup path.
  pub fn bind(
    endpoint: Arc<Endpoint>,
  ) -> Result<Vec<(Self, NamedPipeServer)>> {
    let directory = Arc::new(Directory::open(&endpoint, true)?);
    (0..SLOTS)
      .map(|index| {
        let mut listener = Self {
          endpoint: endpoint.clone(),
          directory: directory.clone(),
          index,
          generation: 0,
        };
        let pipe = listener.next_pipe()?;
        Ok((listener, pipe))
      })
      .collect()
  }
  pub fn next_pipe(&mut self) -> Result<NamedPipeServer> {
    let candidate =
      u32::from_le_bytes(Uuid::new_v4().as_bytes()[..4].try_into()?)
        .max(1);
    self.generation = if candidate == self.generation {
      candidate.wrapping_add(1).max(1)
    } else {
      candidate
    };
    let sd = Descriptor::new(&self.endpoint.local.logon, ACCESS)?;
    let mut attrs = sd.attrs();
    let pipe = unsafe {
      ServerOptions::new()
        .first_pipe_instance(true)
        .reject_remote_clients(true)
        .max_instances(1)
        .in_buffer_size(8192)
        .out_buffer_size(8192)
        .create_with_security_attributes_raw(
          self.endpoint.pipe(self.index, self.generation),
          std::ptr::from_mut(&mut attrs).cast(),
        )
    }?;
    self
      .directory
      .cell(self.index)
      .store(self.generation, Ordering::Release);
    Ok(pipe)
  }
  pub fn permits(&self, access: Access) -> bool {
    (self.index == 0) == (access == Access::Watcher)
  }
  pub fn occupied(&self) {
    self.directory.cell(self.index).store(0, Ordering::Release);
  }
}
impl Drop for Listener {
  fn drop(&mut self) {
    self.occupied();
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  #[tokio::test]
  async fn a03_native_mutual_auth_acl_restart() -> Result<()> {
    timeout(protocol::DEADLINE * 3, check_isolated_pipe()).await?
  }
  async fn check_isolated_pipe() -> Result<()> {
    let ep = Arc::new(Endpoint::isolated()?);
    let mut slots =
      Listener::bind(ep.clone()).context("reserve isolated slots")?;
    ensure!(Listener::bind(ep.clone()).is_err(), "duplicate reservation");
    let (mut listener, mut pipe) = slots.remove(1);
    use windows::Win32::Security::{
      Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT},
      GetAce, ACCESS_ALLOWED_ACE, DACL_SECURITY_INFORMATION,
    };
    let mut acl = std::ptr::null_mut();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
      GetSecurityInfo(
        raw(&pipe),
        SE_KERNEL_OBJECT,
        DACL_SECURITY_INFORMATION,
        None,
        None,
        Some(&mut acl),
        None,
        Some(&mut sd),
      )
    }?;
    let _descriptor = Descriptor(sd);
    ensure!(
      !acl.is_null() && unsafe { (*acl).AceCount } == 2,
      "unexpected pipe DACL"
    );
    for (index, expected) in [0x20000, ACCESS].into_iter().enumerate() {
      let mut ace = std::ptr::null_mut();
      unsafe { GetAce(acl, index as u32, &mut ace) }?;
      let entry = unsafe { &*ace.cast::<ACCESS_ALLOWED_ACE>() };
      let mut trustee = windows::core::PWSTR::null();
      unsafe {
        windows::Win32::Security::Authorization::ConvertSidToStringSidW(
          windows::Win32::Foundation::PSID(
            std::ptr::addr_of!(entry.SidStart).cast_mut().cast(),
          ),
          &mut trustee,
        )
      }?;
      let actual = unsafe { trustee.to_string() };
      unsafe {
        let _ = LocalFree(HLOCAL(trustee.0.cast()));
      }
      let wanted = if index == 0 {
        "S-1-3-4"
      } else {
        &ep.local.logon
      };
      ensure!(actual? == wanted, "unexpected pipe trustee");
      ensure!(
        entry.Header.AceType == 0 && entry.Mask == expected,
        "unexpected ACE {index}: {:x}",
        entry.Mask
      );
    }
    if !ep.local.permits(&ep.local) {
      ensure!(ep.connect().await.is_err(), "restricted host admitted");
      eprintln!("A03 restricted host: fail-closed exercised; positive handshake requires interactive token");
      return Ok(());
    }
    // Misconfigured trust anchor: the real fixture must receive no hello.
    let mut wrong = ep.as_ref().clone();
    wrong.server_image.invalidate_test_anchor();
    ensure!(
      wrong.connect().await.is_err(),
      "mismatched server image admitted"
    );
    pipe.connect().await?;
    let mut byte = [0u8; 1];
    ensure!(
      pipe.read(&mut byte).await.unwrap_or(0) == 0,
      "data sent before server authentication"
    );
    let _ = pipe.disconnect();
    drop(pipe);
    pipe = listener.next_pipe()?;
    for _ in 0..3 {
      let accept = async {
        pipe.connect().await?;
        listener.occupied();
        let (role, peer) =
          ep.admit(&mut pipe).await.context("server admission")?;
        ensure!(
          matches!(role, Access::Read | Access::Control)
            && peer.pid == std::process::id(),
          "unexpected peer"
        );
        let mut changed = ep.as_ref().clone();
        changed.local.ui_access = true;
        ensure!(
          changed.access(&peer) == Access::Read,
          "UIAccess must deny external control"
        );
        use windows::Win32::{
          Foundation::{ERROR_NO_TOKEN, HANDLE},
          Security::TOKEN_QUERY,
          System::Threading::{GetCurrentThread, OpenThreadToken},
        };
        let mut h = HANDLE::default();
        let probe = unsafe {
          OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut h)
        };
        if probe.is_ok() {
          drop(owned(h));
        }
        ensure!(
          probe == Err(ERROR_NO_TOKEN.into()),
          "thread still impersonating"
        );
        let (id, body) = protocol::read_frame(&mut pipe, 128).await?;
        ensure!(id == 1 && body == b"true", "frame");
        Ok::<_, anyhow::Error>(())
      };
      let connect = async {
        let (mut client, peer) =
          ep.connect().await.context("client admission")?;
        ensure!(peer.pid == std::process::id(), "wrong server");
        protocol::write_frame(
          &mut client,
          &protocol::encode(1, &true, 128)?,
        )
        .await
      };
      tokio::try_join!(accept, connect)?;
      pipe.disconnect()?;
      drop(pipe);
      pipe = listener.next_pipe()?;
    }
    drop((pipe, listener, slots));
    ensure!(Directory::open(&ep, false).is_err(), "directory retained");
    ensure!(Listener::bind(ep)?.len() == SLOTS, "failed restart");
    Ok(())
  }
}
