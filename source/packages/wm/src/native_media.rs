//! Event-driven SMTC. Callbacks only queue wakeups; all WinRT calls remain on the worker.
use std::{sync::{Arc,Mutex,mpsc,atomic::{AtomicBool,Ordering}},thread,time::Duration};
use windows::{Foundation::{EventRegistrationToken,TypedEventHandler},Media::Control::{
 GlobalSystemMediaTransportControlsSessionManager as Manager,
 GlobalSystemMediaTransportControlsSession as Session,
 GlobalSystemMediaTransportControlsSessionPlaybackStatus as Playback,
 CurrentSessionChangedEventArgs, SessionsChangedEventArgs, MediaPropertiesChangedEventArgs, PlaybackInfoChangedEventArgs}};
#[link(name="runtimeobject")] extern "system" {fn RoInitialize(kind:u32)->i32;fn RoUninitialize();}
#[derive(Clone,Default,PartialEq)] pub(super) struct Info{pub title:String,pub artist:String,pub playing:bool}
pub(super) struct Worker{info:Arc<Mutex<Info>>,tx:Option<mpsc::SyncSender<u8>>,stop:Arc<AtomicBool>}
struct ManagerEvents{manager:Manager,current:Option<EventRegistrationToken>,sessions:Option<EventRegistrationToken>}
impl ManagerEvents{
 fn new(manager:Manager,tx:&mpsc::SyncSender<u8>)->Self{
  let t=tx.clone();let current=manager.CurrentSessionChanged(&TypedEventHandler::<Manager,CurrentSessionChangedEventArgs>::new(move|_,_|{let _=t.try_send(3);Ok(())})).ok();
  let t=tx.clone();let sessions=manager.SessionsChanged(&TypedEventHandler::<Manager,SessionsChangedEventArgs>::new(move|_,_|{let _=t.try_send(3);Ok(())})).ok();
  Self{manager,current,sessions}
 }
 fn healthy(&self)->bool{self.current.is_some()&&self.sessions.is_some()}
}
impl Drop for ManagerEvents{fn drop(&mut self){if let Some(t)=self.current.take(){let _=self.manager.RemoveCurrentSessionChanged(t);}if let Some(t)=self.sessions.take(){let _=self.manager.RemoveSessionsChanged(t);}}}
struct SessionEvents{session:Session,media:Option<EventRegistrationToken>,playback:Option<EventRegistrationToken>}
impl SessionEvents{
 fn new(session:Session,tx:&mpsc::SyncSender<u8>)->Self{
  let t=tx.clone();let media=session.MediaPropertiesChanged(&TypedEventHandler::<Session,MediaPropertiesChangedEventArgs>::new(move|_,_|{let _=t.try_send(3);Ok(())})).ok();
  let t=tx.clone();let playback=session.PlaybackInfoChanged(&TypedEventHandler::<Session,PlaybackInfoChangedEventArgs>::new(move|_,_|{let _=t.try_send(3);Ok(())})).ok();
  Self{session,media,playback}
 }
 fn healthy(&self)->bool{self.media.is_some()&&self.playback.is_some()}
}
impl Drop for SessionEvents{fn drop(&mut self){if let Some(t)=self.media.take(){let _=self.session.RemoveMediaPropertiesChanged(t);}if let Some(t)=self.playback.take(){let _=self.session.RemovePlaybackInfoChanged(t);}}}
impl Worker{
 pub fn new(enabled:bool)->Self{
  let info=Arc::new(Mutex::new(Info::default()));let stop=Arc::new(AtomicBool::new(false));
  if !enabled{return Self{info,tx:None,stop}}
  let shared=info.clone();let stopped=stop.clone();let(tx,rx)=mpsc::sync_channel(16);let wake=tx.clone();
  let result=thread::Builder::new().name("native-media".into()).spawn(move||{
   if unsafe{RoInitialize(1)}<0{return}struct Apartment;impl Drop for Apartment{fn drop(&mut self){unsafe{RoUninitialize();}}}let _apt=Apartment;
   let mut manager:Option<ManagerEvents>=None;let mut subscribed:Option<SessionEvents>=None;let mut action=None;
   while !stopped.load(Ordering::Acquire){
    if manager.is_none(){manager=Manager::RequestAsync().and_then(|a|a.get()).ok().map(|m|ManagerEvents::new(m,&wake));}
    let current=manager.as_ref().and_then(|m|m.manager.GetCurrentSession().ok());
    if subscribed.as_ref().map(|s|&s.session)!=current.as_ref(){drop(subscribed.take());subscribed=current.map(|s|SessionEvents::new(s,&wake));}
    let mut next=Info::default();let mut read_ok=true;
    if let Some(events)=&subscribed{
     let session=&events.session;
     if let Some(a)=action.take(){let op=match a{0=>session.TrySkipPreviousAsync(),1=>session.TryTogglePlayPauseAsync(),2=>session.TrySkipNextAsync(),_=>unreachable!()};if let Ok(op)=op{let _=op.get();}}
     match session.TryGetMediaPropertiesAsync().and_then(|a|a.get()){
      Ok(props)=>{next.title=props.Title().map(|s|s.to_string_lossy()).unwrap_or_default();next.artist=props.Artist().map(|s|s.to_string_lossy()).unwrap_or_default();},Err(_)=>read_ok=false}
     match session.GetPlaybackInfo().and_then(|p|p.PlaybackStatus()){Ok(s)=>next.playing=s==Playback::Playing,Err(_)=>read_ok=false}
    }else{action=None;}
    if let Ok(mut state)=shared.lock(){if *state!=next{*state=next;}}
    let healthy=read_ok&&manager.as_ref().is_some_and(ManagerEvents::healthy)&&subscribed.as_ref().map_or(true,SessionEvents::healthy);
    // Maintain the original 2s poll if subscriptions fail; heartbeat catches missed events.
    let interval=if healthy{15}else{2};
    match rx.recv_timeout(Duration::from_secs(interval)){Ok(a) if a<=2=>action=Some(a),Ok(_)=>{},Err(mpsc::RecvTimeoutError::Timeout)=>{},Err(mpsc::RecvTimeoutError::Disconnected)=>break}
   }
   // Session tokens are revoked before manager and before RoUninitialize.
   drop(subscribed);drop(manager);
  });Self{info,tx:result.ok().map(|_|tx),stop}
 }
 pub fn info(&self)->Info{self.info.lock().map(|i|i.clone()).unwrap_or_default()}
 pub fn send(&self,a:u8){if a<=2{if let Some(tx)=&self.tx{let _=tx.try_send(a);}}}
}
impl Drop for Worker{fn drop(&mut self){self.stop.store(true,Ordering::Release);if let Some(tx)=&self.tx{let _=tx.try_send(4);}}}
