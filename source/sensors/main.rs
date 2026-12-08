#![cfg_attr(not(test), windows_subsystem = "windows")]
use std::{ffi::c_void, io, path::Path, os::windows::ffi::OsStrExt, ptr, sync::atomic::{AtomicI32, Ordering, fence}, time::{Duration, SystemTime, UNIX_EPOCH}};
type H = isize;
const SIZE: usize = 80;
const MAP: &str = r"Local\YasbHardwareSensorsV1";
const MUTEX: &str = r"Local\YasbHardwareSensorsWriterV1";
#[link(name="kernel32")]
extern "system" {
    fn CreateMutexW(sa:*const c_void, initial:i32, name:*const u16)->H;
    fn GetLastError()->u32;
    fn CloseHandle(h:H)->i32;
    fn CreateFileMappingW(file:H, sa:*const c_void, protect:u32, hi:u32, lo:u32, name:*const u16)->H;
    fn MapViewOfFile(h:H, access:u32, hi:u32, lo:u32, len:usize)->*mut u8;
    fn UnmapViewOfFile(p:*const c_void)->i32;
    fn LoadLibraryExW(path:*const u16, file:H, flags:u32)->H;
    fn GetProcAddress(module:H, name:*const u8)->*const c_void;
    fn FreeLibrary(module:H)->i32;
}
fn wide(s:&std::ffi::OsStr)->Vec<u16>{s.encode_wide().chain(Some(0)).collect()}
struct Handle(H);
impl Drop for Handle {fn drop(&mut self){unsafe{CloseHandle(self.0);}}}
struct View(*mut u8);
impl Drop for View {fn drop(&mut self){unsafe{UnmapViewOfFile(self.0.cast());}}}
struct Library(H);
impl Drop for Library {fn drop(&mut self){unsafe{FreeLibrary(self.0);}}}
fn payload(stamp:i64, temp:Option<f64>)->[u8;76] {
    let mut b=[0;76];
    b[0..4].copy_from_slice(&1u32.to_le_bytes());
    b[4..12].copy_from_slice(&stamp.to_le_bytes());
    if let Some(t)=temp.filter(|t|t.is_finite() && *t>0.0 && *t<=125.0){
        b[12..16].copy_from_slice(&2u32.to_le_bytes());
        b[28..36].copy_from_slice(&t.to_le_bytes());
    }
    b
}
fn now()->i64{SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as i64}
unsafe fn publish(view:&View, temp:Option<f64>){
    let seq=&*view.0.cast::<AtomicI32>();
    let odd=(seq.load(Ordering::Relaxed)&!1).wrapping_add(1);
    seq.store(odd,Ordering::SeqCst); fence(Ordering::SeqCst);
    let b=payload(now(),temp);
    for (i,value) in b.iter().enumerate(){ptr::write_volatile(view.0.add(4+i),*value);}
    fence(Ordering::SeqCst);seq.store(odd.wrapping_add(1),Ordering::SeqCst);
}
type Open=unsafe extern "C" fn()->i32;
type Read=unsafe extern "C" fn(*mut f64)->i32;
type Close=unsafe extern "C" fn();
fn run(dir:&Path)->Result<(),String>{unsafe{
    let h=CreateMutexW(ptr::null(),1,wide(MUTEX.as_ref()).as_ptr());
    let error=GetLastError();
    if h==0{return Err(format!("mutex: {error}"));}
    let _mutex=Handle(h);
    if error==183{return Err("collector already running".into());}
    let lib=Library(LoadLibraryExW(wide(dir.join("AuroraAmdTemp.dll").as_os_str()).as_ptr(),0,0x100|0x800));
    if lib.0==0{return Err(format!("load bridge: {}",io::Error::last_os_error()));}
    let op=GetProcAddress(lib.0,b"sensor_open\0".as_ptr());
    let rd=GetProcAddress(lib.0,b"sensor_read\0".as_ptr());
    let cl=GetProcAddress(lib.0,b"sensor_close\0".as_ptr());
    if op.is_null()||rd.is_null()||cl.is_null(){return Err("missing bridge exports".into());}
    let open:Open=std::mem::transmute(op);let read:Read=std::mem::transmute(rd);let close:Close=std::mem::transmute(cl);
    let status=open();if status!=0{return Err(format!("AMD SDK init: {status}"));}
    struct Cleanup(Close);impl Drop for Cleanup{fn drop(&mut self){unsafe{(self.0)();}}}
    let _cleanup=Cleanup(close);
    let h=CreateFileMappingW(-1,ptr::null(),4,0,SIZE as u32,wide(MAP.as_ref()).as_ptr());
    if h==0{return Err(format!("mapping: {}",io::Error::last_os_error()));}
    let map=Handle(h);
    let view=View(MapViewOfFile(map.0,2,0,0,SIZE));
    if view.0.is_null(){std::mem::forget(view);return Err(format!("map view: {}",io::Error::last_os_error()));}
    let mut failures=0;
    loop {
        let mut t=0.0;
        let rc=read(&mut t);
        let valid=rc==0&&t.is_finite()&&t>0.0&&t<=125.0;
        publish(&view,valid.then_some(t));
        if valid {failures=0;} else {failures+=1;if failures>=10{return Err(format!("AMD temperature unavailable: {rc}"));}}
        // AMD asks for no more than one GetCPUParameters call per second.
        std::thread::sleep(Duration::from_millis(1100));
    }
}}
fn main(){
    let Ok(exe)=std::env::current_exe() else {std::process::exit(1)};
    let dir=exe.parent().expect("exe directory");
    if let Err(e)=run(dir){let _=std::fs::write(dir.join("rust-sensors-error.txt"),e);std::process::exit(1)}
}
#[cfg(test)]mod tests{use super::*;
 #[test]fn protocol(){let b=payload(123,Some(42.5));assert_eq!(b.len(),76);assert_eq!(u32::from_le_bytes(b[0..4].try_into().unwrap()),1);assert_eq!(i64::from_le_bytes(b[4..12].try_into().unwrap()),123);assert_eq!(u32::from_le_bytes(b[12..16].try_into().unwrap()),2);assert_eq!(f64::from_le_bytes(b[28..36].try_into().unwrap()),42.5);}
 #[test]fn invalid(){for t in [None,Some(f64::NAN),Some(0.0),Some(126.0)]{assert_eq!(&payload(1,t)[12..16], &[0;4]);}}
}
