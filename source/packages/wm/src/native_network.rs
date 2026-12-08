//! Native WLAN + radio control. All calls run on a popup-scoped worker.
use super::*;
use windows::Devices::Radios::{Radio, RadioKind, RadioState, RadioAccessStatus};
#[link(name="runtimeobject")] extern "system" {fn RoInitialize(kind:u32)->i32;fn RoUninitialize();}
#[repr(C)] #[derive(Clone,Copy,Debug,PartialEq,Eq)] pub(super) struct Guid([u32;4]);
#[repr(C)] #[derive(Clone,Copy)] struct Interface {id:Guid,description:[u16;256],state:u32}
#[repr(C)] #[derive(Clone,Copy)] struct Ssid {len:u32,bytes:[u8;32]}
#[repr(C)] struct Available {profile:[u16;256],ssid:Ssid,bss:u32,bssid_count:u32,connectable:i32,reason:u32,phy_count:u32,phy:[u32;8],more_phy:i32,signal:u32,secure:i32,auth:u32,cipher:u32,flags:u32,reserved:u32}
#[repr(C)] struct ConnectParams {mode:u32,profile:*const u16,ssid:*const Ssid,bssid:*const c_void,bss:u32,flags:u32}
#[link(name="wlanapi")] extern "system" {
 fn WlanOpenHandle(version:u32,reserved:*const c_void,negotiated:*mut u32,handle:*mut H)->u32;
 fn WlanCloseHandle(h:H,reserved:*const c_void)->u32;
 fn WlanEnumInterfaces(h:H,reserved:*const c_void,list:*mut *mut c_void)->u32;
 fn WlanGetAvailableNetworkList(h:H,id:*const Guid,flags:u32,reserved:*const c_void,list:*mut *mut c_void)->u32;
 fn WlanScan(h:H,id:*const Guid,ssid:*const Ssid,ie:*const c_void,reserved:*const c_void)->u32;
 fn WlanConnect(h:H,id:*const Guid,params:*const ConnectParams,reserved:*const c_void)->u32;
 fn WlanDisconnect(h:H,id:*const Guid,reserved:*const c_void)->u32;
 fn WlanFreeMemory(p:*mut c_void);
}
struct Handle(H);impl Drop for Handle{fn drop(&mut self){unsafe{WlanCloseHandle(self.0,std::ptr::null());}}}
struct Buffer(*mut c_void);impl Drop for Buffer{fn drop(&mut self){if !self.0.is_null(){unsafe{WlanFreeMemory(self.0);}}}}
fn check(code:u32)->Result<(),String>{if code==0{Ok(())}else if code==5{Err("Wi-Fi access denied: check Windows Location permissions".into())}else{Err(format!("WLAN error {code}"))}}
unsafe fn open()->Result<Handle,String>{let(mut v,mut h)=(0,0);check(WlanOpenHandle(2,std::ptr::null(),&mut v,&mut h))?;Ok(Handle(h))}
unsafe fn items<T>(b:&Buffer)->&[T]{if b.0.is_null(){return &[]}let p=b.0.cast::<u32>();let n=(*p as usize).min(2048);std::slice::from_raw_parts(p.add(2).cast::<T>(),n)}
unsafe fn interfaces(h:H)->Result<Buffer,String>{let mut b=Buffer(std::ptr::null_mut());check(WlanEnumInterfaces(h,std::ptr::null(),&mut b.0))?;Ok(b)}
#[derive(Clone)] pub(super) struct Network {pub name:String,pub profile:String,pub signal:u32,pub connected:bool,pub secure:bool,pub connectable:bool,id:Guid,ssid:Ssid,bss:u32}
fn utf16(s:&[u16])->String{String::from_utf16_lossy(&s[..s.iter().position(|&x|x==0).unwrap_or(s.len())])}
unsafe fn networks(scan:bool)->Result<Vec<Network>,String>{let h=open()?;let list=interfaces(h.0)?;let mut result=Vec::new();let mut errors=Vec::new();
 for i in items::<Interface>(&list){if scan{let code=WlanScan(h.0,&i.id,std::ptr::null(),std::ptr::null(),std::ptr::null());if code!=0{errors.push(code);}}
 let mut b=Buffer(std::ptr::null_mut());let code=WlanGetAvailableNetworkList(h.0,&i.id,0,std::ptr::null(),&mut b.0);if code!=0{errors.push(code);continue}
 for n in items::<Available>(&b){let name=String::from_utf8_lossy(&n.ssid.bytes[..(n.ssid.len as usize).min(32)]).into_owned();if name.is_empty(){continue}result.push(Network{name,profile:utf16(&n.profile),signal:n.signal.min(100),connected:n.flags&1!=0,secure:n.secure!=0,connectable:n.connectable!=0,id:i.id,ssid:n.ssid,bss:n.bss});}}
 if result.is_empty(){if let Some(c)=errors.first(){check(*c)?;}}result.sort_by_key(|n|(!n.connected,std::cmp::Reverse(n.signal)));Ok(result)}
unsafe fn connect(n:&Network)->Result<(),String>{let h=open()?;if n.connected{return check(WlanDisconnect(h.0,&n.id,std::ptr::null()))}if !n.connectable{return Err("Network is not connectable".into())}if n.secure&&n.profile.is_empty(){return Err("New protected network: add its password in Windows once".into())}
 let profile=wide(&n.profile);let params=ConnectParams{mode:if n.profile.is_empty(){3}else{0},profile:if n.profile.is_empty(){std::ptr::null()}else{profile.as_ptr()},ssid:if n.profile.is_empty(){&n.ssid}else{std::ptr::null()},bssid:std::ptr::null(),bss:n.bss,flags:0};check(WlanConnect(h.0,&n.id,&params,std::ptr::null()))}
fn radios()->Result<Vec<Radio>,String>{let v=Radio::GetRadiosAsync().and_then(|a|a.get()).map_err(|e|e.to_string())?;let n=v.Size().map_err(|e|e.to_string())?;Ok((0..n).filter_map(|i|v.GetAt(i).ok()).collect())}
fn state(kind:RadioKind,rs:&[Radio])->Option<bool>{let mut found=false;let mut on=false;for r in rs{if r.Kind().ok()==Some(kind){if let Ok(s)=r.State(){found=true;on|=s==RadioState::On;}}}found.then_some(on)}
fn toggle(kind:RadioKind)->Result<(),String>{let access=Radio::RequestAccessAsync().and_then(|a|a.get()).map_err(|e|e.to_string())?;if access!=RadioAccessStatus::Allowed{return Err("Windows denied radio control".into())}let rs=radios()?;let on=state(kind,&rs).ok_or("No radio adapter")?;for r in rs{if r.Kind().ok()==Some(kind){let s=r.SetStateAsync(if on{RadioState::Off}else{RadioState::On}).and_then(|a|a.get()).map_err(|e|e.to_string())?;if s!=RadioAccessStatus::Allowed{return Err("Radio change denied by Windows".into())}}}Ok(())}
#[derive(Clone,Default)] pub(super) struct Status {pub wifi:Option<bool>,pub bluetooth:Option<bool>,pub networks:Vec<Network>,pub error:String,pub message:String}
#[derive(Clone)] pub(super) enum Request{Scan,Wifi, Bluetooth, Connect(Network)}
pub(super) struct Worker{pub rx:mpsc::Receiver<Status>,tx:mpsc::SyncSender<Request>}
impl Worker{pub fn new()->Self{let(tx,requests)=mpsc::sync_channel(2);let(out,rx)=mpsc::channel();let _=thread::Builder::new().name("aurora-network".into()).spawn(move||{
 let init=unsafe{RoInitialize(1)};struct Apt(bool);impl Drop for Apt{fn drop(&mut self){if self.0{unsafe{RoUninitialize();}}}}let _apt=Apt(init>=0);let mut request=None;let mut scanned=false;let mut message=String::new();let mut error=String::new();loop{if let Some(r)=request.take(){message.clear();error.clear();let result=match r{Request::Scan=>{scanned=true;Ok(())},Request::Wifi=>toggle(RadioKind::WiFi),Request::Bluetooth=>toggle(RadioKind::Bluetooth),Request::Connect(n)=>unsafe{connect(&n)}};match result{Ok(())=>message="Request sent; waiting for Windows status".into(),Err(e)=>error=e}}
 let rs=radios().unwrap_or_default();let wifi=state(RadioKind::WiFi,&rs);let bluetooth=state(RadioKind::Bluetooth,&rs);let nets=if wifi==Some(false){Ok(Vec::new())}else{unsafe{networks(scanned)}};scanned=false;let (networks,neterr)=match nets{Ok(n)=>(n,String::new()),Err(e)=>(Vec::new(),e)};let e=if error.is_empty(){neterr}else{error.clone()};if out.send(Status{wifi,bluetooth,networks,error:e,message:message.clone()}).is_err(){break}match requests.recv_timeout(Duration::from_secs(3)){Ok(r)=>request=Some(r),Err(mpsc::RecvTimeoutError::Timeout)=>{},Err(mpsc::RecvTimeoutError::Disconnected)=>break}}
 });Self{rx,tx}}pub fn send(&self,r:Request)->bool{self.tx.try_send(r).is_ok()}}
#[cfg(test)] mod tests{use super::*;#[test]fn wlan_abi(){assert_eq!(std::mem::size_of::<Interface>(),532);assert_eq!(std::mem::size_of::<Available>(),628);assert_eq!(std::mem::size_of::<ConnectParams>(),40);}}
