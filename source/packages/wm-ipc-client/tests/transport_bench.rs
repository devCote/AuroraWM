//! Opt-in echo fixture. Never opens an installed Aurora endpoint.
#![cfg(windows)]
use anyhow::{ensure, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::{
  net::SocketAddr,
  sync::Arc,
  time::{Duration, Instant},
};
use tokio::{
  net::{windows::named_pipe::NamedPipeClient, TcpListener, TcpStream},
  task::JoinSet,
};
use tokio_tungstenite::{
  accept_async, client_async, tungstenite::Message, WebSocketStream,
};
use windows::Win32::{
  Foundation::{CloseHandle, FILETIME},
  System::{
    Diagnostics::ToolHelp::{
      CreateToolhelp32Snapshot, Thread32First, Thread32Next,
      TH32CS_SNAPTHREAD, THREADENTRY32,
    },
    ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
    Threading::{
      GetCurrentProcess, GetProcessHandleCount, GetProcessTimes,
    },
  },
};
use wm_ipc_client::{
  native::{Endpoint, Listener},
  protocol::*,
};

const PAYLOAD: &str = "\"abcdefghijklmnop\""; // same 18 JSON bytes on both transports
const EVENT_COUNT: usize = 2000;
enum Transport {
  Pipe(Arc<Endpoint>),
  Ws(SocketAddr),
}
enum Link {
  Pipe(NamedPipeClient),
  Ws(WebSocketStream<TcpStream>),
}
impl Transport {
  async fn start(
    native: bool,
    workers: &mut JoinSet<Result<()>>,
  ) -> Result<Self> {
    if native {
      let ep = Arc::new(Endpoint::isolated()?);
      for (mut listener, mut pipe) in Listener::bind(ep.clone())? {
        let ep = ep.clone();
        workers.spawn(async move {
          loop {
            pipe.connect().await?;
            listener.occupied();
            if ep.admit(&mut pipe).await.is_ok() {
              while let Ok((id, body)) =
                read_frame(&mut pipe, REQUEST_LIMIT).await
              {
                let events = body == b"\"events\"";
                let frame = encode(
                  if events { 0 } else { id },
                  &"abcdefghijklmnop",
                  RESPONSE_LIMIT,
                )?;
                let count = if events { EVENT_COUNT } else { 1 };
                let mut closed = false;
                for _ in 0..count {
                  if write_frame(&mut pipe, &frame).await.is_err() {
                    closed = true;
                    break;
                  }
                }
                if closed {
                  break;
                }
              }
            }
            let _ = pipe.disconnect();
            drop(pipe);
            pipe = listener.next_pipe()?;
          }
        });
      }
      Ok(Self::Pipe(ep))
    } else {
      let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
      let addr = listener.local_addr()?;
      workers.spawn(async move{
        let mut streams=JoinSet::new();
        loop{
          tokio::select!{
            res=listener.accept()=>{
              let (tcp,_)=res?;
              streams.spawn(async move {
                let mut ws=accept_async(tcp).await?;
                while let Some(Ok(Message::Text(text)))=ws.next().await{
                  let count=if text.as_str()=="\"events\"" {EVENT_COUNT}else{1};
                  for _ in 0..count{ws.send(Message::Text(PAYLOAD.into())).await?;}
                }
                Ok::<_,anyhow::Error>(())
              });
            }
            _=streams.join_next(),if !streams.is_empty()=>{}
          }
        }
      });
      Ok(Self::Ws(addr))
    }
  }
  async fn connect(&self) -> Result<Link> {
    Ok(match self {
      Self::Pipe(ep) => Link::Pipe(ep.connect().await?.0),
      Self::Ws(a) => Link::Ws(
        client_async(format!("ws://{a}"), TcpStream::connect(a).await?)
          .await?
          .0,
      ),
    })
  }
}
impl Link {
  async fn send(&mut self, id: u64, events: bool) -> Result<()> {
    let value = if events { "events" } else { "abcdefghijklmnop" };
    match self {
      Self::Pipe(p) => {
        write_frame(p, &encode(id, &value, REQUEST_LIMIT)?).await?
      }
      Self::Ws(ws) => {
        ws.send(Message::Text(serde_json::to_string(value)?.into()))
          .await?
      }
    }
    Ok(())
  }
  async fn receive(&mut self, id: u64) -> Result<()> {
    match self {
      Self::Pipe(p) => {
        let (actual, data) = read_frame(p, RESPONSE_LIMIT).await?;
        ensure!(actual == id && data == PAYLOAD.as_bytes(), "pipe echo");
      }
      Self::Ws(ws) => {
        ensure!(
          ws.next().await.context("EOF")??.into_text()?.as_str()
            == PAYLOAD,
          "ws echo"
        );
      }
    }
    Ok(())
  }
  async fn round(&mut self, id: u64) -> Result<()> {
    self.send(id, false).await?;
    self.receive(id).await
  }
}
fn cpu_ticks() -> Result<u64> {
  unsafe {
    let me = GetCurrentProcess();
    let mut a = FILETIME::default();
    let mut b = a;
    let mut k = a;
    let mut u = a;
    GetProcessTimes(me, &mut a, &mut b, &mut k, &mut u)?;
    let ticks = |v: FILETIME| {
      (u64::from(v.dwHighDateTime) << 32) | u64::from(v.dwLowDateTime)
    };
    Ok(ticks(k) + ticks(u))
  }
}
fn process() -> Result<serde_json::Value> {
  unsafe {
    let me = GetCurrentProcess();
    let mut mem = PROCESS_MEMORY_COUNTERS_EX::default();
    let len = size_of_val(&mem) as u32;
    GetProcessMemoryInfo(me, std::ptr::from_mut(&mut mem).cast(), len)?;
    let mut handles = 0;
    GetProcessHandleCount(me, &mut handles)?;
    let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)?;
    let mut entry = THREADENTRY32 {
      dwSize: size_of::<THREADENTRY32>() as u32,
      ..Default::default()
    };
    let mut threads = 0;
    let mut ok = Thread32First(snapshot, &mut entry);
    while ok.is_ok() {
      if entry.th32OwnerProcessID == std::process::id() {
        threads += 1;
      }
      ok = Thread32Next(snapshot, &mut entry);
    }
    CloseHandle(snapshot)?;
    Ok(
      json!({"ws":mem.WorkingSetSize,"private":mem.PrivateUsage,"handles":handles,"threads":threads}),
    )
  }
}
fn percentiles(mut samples: Vec<u128>) -> [u128; 3] {
  samples.sort_unstable();
  [50, 95, 99].map(|p| samples[(samples.len() * p).div_ceil(100) - 1])
}
async fn measure(native: bool) -> Result<()> {
  let base = process()?;
  let mut workers = JoinSet::new();
  let t = Instant::now();
  let transport = Arc::new(Transport::start(native, &mut workers).await?);
  let startup = t.elapsed().as_nanos();
  let t = Instant::now();
  let mut one = transport.connect().await?;
  let connect = t.elapsed().as_nanos();
  let t = Instant::now();
  one.round(1).await?;
  let first = t.elapsed().as_nanos();
  let idle1 = process()?;
  let begin_cpu = cpu_ticks()?;
  let t = Instant::now();
  tokio::time::sleep(Duration::from_secs(2)).await;
  let idle_ticks = cpu_ticks()? - begin_cpu;
  let idle_ns = t.elapsed().as_nanos();
  let idle2 = process()?;
  for i in 2..102 {
    one.round(i).await?;
  }
  let t = Instant::now();
  let mut per = Vec::with_capacity(5000);
  for i in 102..5102 {
    let r = Instant::now();
    one.round(i).await?;
    per.push(r.elapsed().as_nanos());
  }
  let seq = t.elapsed().as_nanos();
  let pct = percentiles(per);
  let t = Instant::now();
  one.send(5102, true).await?;
  for _ in 0..EVENT_COUNT {
    one.receive(0).await?;
  }
  let stream = t.elapsed().as_nanos();
  let mut slow = transport.connect().await?;
  slow.send(1, true).await?;
  let t = Instant::now();
  one.round(5103).await?;
  let slow_peer = t.elapsed().as_nanos();
  drop(slow);
  let (tx, rx) = std::sync::mpsc::sync_channel(1);
  let owner = std::thread::spawn(move || {
    let (ev, dispatcher) = wm_platform::EventLoop::new()?;
    tx.send(dispatcher).unwrap();
    ev.run()
  });
  let dispatcher = rx.recv_timeout(Duration::from_secs(5))?;
  let mut clients = Vec::new();
  for _ in 0..4 {
    clients.push(transport.connect().await?);
  }
  let gate = Arc::new(tokio::sync::Barrier::new(5));
  let mut senders = JoinSet::new();
  for mut cli in clients {
    let gate = gate.clone();
    senders.spawn(async move {
      gate.wait().await;
      for id in 1..=2500 {
        cli.round(id).await?;
      }
      Ok::<_, anyhow::Error>(())
    });
  }
  let t = Instant::now();
  gate.wait().await;
  let load = std::thread::spawn(move || -> Result<_> {
    let mut samples = Vec::new();
    for _ in 0..500 {
      let t = Instant::now();
      dispatcher.dispatch_sync(|| ())?;
      samples.push(t.elapsed().as_nanos());
    }
    dispatcher.stop_event_loop()?;
    Ok(percentiles(samples))
  });
  while let Some(r) = senders.join_next().await {
    r??;
  }
  let multi = t.elapsed().as_nanos();
  let dispatch = load.join().unwrap()?;
  owner.join().unwrap()?;
  drop(one);
  let mut churn = Vec::new();
  for _ in 0..3 {
    for _ in 0..100 {
      let mut c = transport.connect().await?;
      c.round(1).await?;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    churn.push(process()?);
  }
  workers.shutdown().await;
  drop(transport);
  tokio::time::sleep(Duration::from_millis(50)).await;
  println!(
    "METRIC {}",
    json!({"native":native,"startup":startup,"connect":connect,"first":first,"sequential":seq,"p":pct,"multi":multi,"stream":stream,"other":slow_peer,"dispatch":dispatch,"idle_ns":idle_ns,"idle_ticks":idle_ticks,"before":base,"idle1":idle1,"idle2":idle2,"churn":churn,"end":process()?})
  );
  Ok(())
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "isolated release benchmark"]
async fn a03_named_pipe_benchmark() -> Result<()> {
  tokio::time::timeout(Duration::from_secs(60), measure(true)).await?
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "isolated release benchmark"]
async fn a03_websocket_benchmark() -> Result<()> {
  tokio::time::timeout(Duration::from_secs(60), measure(false)).await?
}
