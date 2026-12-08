//! Experimental read-only Explorer notification snapshot. No Explorer injection,
//! registry writes, shell replacement, synthetic mouse clicks or guessed callbacks.
use super::*;
use std::sync::atomic::{AtomicU32,Ordering};
use windows::core::GUID;
const CLSID:GUID=GUID::from_u128(0x25DEAD04_1EAC_4911_9E3A_AD0A4AB560FD);
const IID:GUID=GUID::from_u128(0xD133CE13_3537_48BA_93A7_AFCD5D2053B4);
const CALLBACK:GUID=GUID::from_u128(0xD782CCBA_AFB0_43F1_94DB_FDA3779EACCB);
const UNKNOWN:GUID=GUID::from_u128(0x00000000_0000_0000_C000_000000000046);
#[link(name="ole32")] extern "system"{fn CoInitializeEx(p:*mut c_void,flags:u32)->i32;fn CoUninitialize();fn CoCreateInstance(clsid:*const GUID,outer:*mut c_void,context:u32,iid:*const GUID,out:*mut *mut c_void)->i32;}
#[link(name="user32")] extern "system"{fn IsWindow(h:H)->i32;}
#[repr(C)] struct NotifyItem{exe:*const u16,tip:*const u16,icon:H,hwnd:H,preference:u32,id:u32,guid:GUID}
#[repr(C)] struct Vtable{query:unsafe extern "system" fn(*mut c_void,*const GUID,*mut *mut c_void)->i32,add:unsafe extern "system" fn(*mut c_void)->u32,release:unsafe extern "system" fn(*mut c_void)->u32,register:unsafe extern "system" fn(*mut c_void,*mut Callback,*mut u32)->i32,unregister:unsafe extern "system" fn(*mut c_void,*mut u32)->i32}
#[repr(C)] struct CallbackVtable{query:unsafe extern "system" fn(*mut Callback,*const GUID,*mut *mut c_void)->i32,add:unsafe extern "system" fn(*mut Callback)->u32,release:unsafe extern "system" fn(*mut Callback)->u32,notify:unsafe extern "system" fn(*mut Callback,u32,*const NotifyItem)->i32}
#[repr(C)] struct Callback{vtable:*const CallbackVtable,refs:AtomicU32,items:Mutex<Vec<Item>>}
struct OwnedIcon(H);impl Drop for OwnedIcon{fn drop(&mut self){unsafe{DestroyIcon(self.0);}}}
#[derive(Clone)] pub(super) struct Item{pub name:String,pub tip:String,icon:Arc<OwnedIcon>,hwnd:H,id:u32,guid:GUID}
impl Item{pub fn icon(&self)->H{self.icon.0}}
unsafe fn string(p:*const u16)->String{if p.is_null(){return String::new()}let mut n=0;while n<1024&&*p.add(n)!=0{n+=1}String::from_utf16_lossy(std::slice::from_raw_parts(p,n))}
unsafe extern "system" fn query(this:*mut Callback,iid:*const GUID,out:*mut *mut c_void)->i32{if out.is_null()||iid.is_null(){return 0x80004003u32 as i32}*out=std::ptr::null_mut();if *iid==UNKNOWN||*iid==CALLBACK{*out=this.cast();add(this);0}else{0x80004002u32 as i32}}
unsafe extern "system" fn add(this:*mut Callback)->u32{(*this).refs.fetch_add(1,Ordering::Relaxed)+1}
unsafe extern "system" fn release(this:*mut Callback)->u32{let n=(*this).refs.fetch_sub(1,Ordering::Release)-1;if n==0{std::sync::atomic::fence(Ordering::Acquire);drop(Box::from_raw(this));}n}
unsafe extern "system" fn notify(this:*mut Callback,_event:u32,n:*const NotifyItem)->i32{let _=std::panic::catch_unwind(||unsafe{if n.is_null(){return}let n=&*n;if n.hwnd==0||n.icon==0||IsWindow(n.hwnd)==0{return}let h=CopyIcon(n.icon);if h==0{return}let exe=string(n.exe);let tip=string(n.tip);let name=std::path::Path::new(&exe).file_stem().and_then(|s|s.to_str()).unwrap_or("Tray app").to_owned();let item=Item{name,tip,icon:Arc::new(OwnedIcon(h)),hwnd:n.hwnd,id:n.id,guid:n.guid};if let Ok(mut items)=(*this).items.lock(){if let Some(i)=items.iter().position(|i|i.hwnd==item.hwnd&&i.id==item.id&&i.guid==item.guid){items[i]=item;}else if items.len()<256{items.push(item);}}});0}
static VT:CallbackVtable=CallbackVtable{query,add,release,notify};
unsafe fn snapshot()->Result<Vec<Item>,String>{let mut p:*mut c_void=std::ptr::null_mut();let hr=CoCreateInstance(&CLSID,std::ptr::null_mut(),23,&IID,&mut p);if hr<0||p.is_null(){return Err(format!("Explorer tray interface unavailable ({hr:#x})"))}let v=&**(p as *const *const Vtable);let cb=Box::into_raw(Box::new(Callback{vtable:&VT,refs:AtomicU32::new(1),items:Mutex::new(Vec::new())}));let mut cookie=0;let hr=(v.register)(p,cb,&mut cookie);if hr>=0{(v.unregister)(p,&mut cookie);}let result=(*cb).items.lock().map(|i|i.clone()).unwrap_or_default();release(cb);(v.release)(p);if hr<0{Err(format!("Explorer tray snapshot failed ({hr:#x})"))}else{Ok(result)}}
// Invoke only a real exposed tray UIA element with the exact tooltip/name.
// Hidden icons don't expose a UIA element; never send guessed WM_APP messages.
#[repr(C)] struct Identifier{size:u32,hwnd:H,id:u32,guid:GUID}
#[link(name="shell32")] extern "system"{fn Shell_NotifyIconGetRect(id:*const Identifier,r:*mut Rect)->i32;}
unsafe fn invoke(i:&Item)->Result<(),String>{use windows::{core::ComInterface,Win32::{Foundation::POINT,System::Com::{CoCreateInstance as create,CLSCTX_INPROC_SERVER},UI::Accessibility::{CUIAutomation,IUIAutomation,IUIAutomationInvokePattern,UIA_InvokePatternId}}};
 if i.tip.is_empty(){return Err("No exact tray tooltip to identify action".into())}let mut r=Rect::default();let id=Identifier{size:std::mem::size_of::<Identifier>()as u32,hwnd:i.hwnd,id:i.id,guid:i.guid};if Shell_NotifyIconGetRect(&id,&mut r)<0||r.right<=r.left||r.bottom<=r.top{return Err("Hidden icon: Explorer does not expose an actionable element".into())}let a:IUIAutomation=create(&CUIAutomation,None,CLSCTX_INPROC_SERVER).map_err(|e|e.to_string())?;let e=a.ElementFromPoint(POINT{x:(r.left+r.right)/2,y:(r.top+r.bottom)/2}).map_err(|e|e.to_string())?;let name=e.CurrentName().map_err(|e|e.to_string())?.to_string();if name.trim()!=i.tip.trim(){return Err("Hidden or unavailable icon: no matching Explorer control".into())}let p:IUIAutomationInvokePattern=e.GetCurrentPattern(UIA_InvokePatternId).and_then(|x|x.cast()).map_err(|e|e.to_string())?;p.Invoke().map_err(|e|e.to_string())}
#[derive(Clone,Default)] pub(super) struct Status{pub items:Vec<Item>,pub error:String}
pub(super) struct Worker{pub rx:mpsc::Receiver<Status>,tx:mpsc::SyncSender<Option<Item>>}
impl Worker{pub fn new()->Self{let(tx,req)=mpsc::sync_channel::<Option<Item>>(2);let(out,rx)=mpsc::channel();let _=thread::Builder::new().name("aurora-tray".into()).spawn(move||{let hr=unsafe{CoInitializeEx(std::ptr::null_mut(),0)};if hr<0{let _=out.send(Status{items:Vec::new(),error:format!("Tray COM initialization: {hr:#x}")});return}struct Apt;impl Drop for Apt{fn drop(&mut self){unsafe{CoUninitialize()}}}let _apt=Apt;let mut err=String::new();loop{let (items,e)=match unsafe{snapshot()}{Ok(i)=>(i,String::new()),Err(e)=>(Vec::new(),e)};if out.send(Status{items,error:if err.is_empty(){e}else{err.clone()}}).is_err(){break}match req.recv_timeout(Duration::from_secs(4)){Ok(Some(i))=>err=unsafe{invoke(&i)}.err().unwrap_or_default(),Ok(None)=>err.clear(),Err(mpsc::RecvTimeoutError::Timeout)=>{},Err(mpsc::RecvTimeoutError::Disconnected)=>break}}});Self{rx,tx}}pub fn send(&self,i:Option<Item>){let _=self.tx.try_send(i);}}
