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
    fn WaitForSingleObject(h:H, millis:u32)->u32;
    fn ReleaseMutex(h:H)->i32;
}
#[link(name="shell32")]
extern "system" { fn SHGetFolderPathW(hwnd:H, csidl:i32, token:H, flags:u32, path:*mut u16)->i32; }
fn program_files()->Result<std::path::PathBuf,String>{
    use std::os::windows::ffi::OsStringExt;
    let mut b=[0u16;260];
    let hr=unsafe{SHGetFolderPathW(0,0x26,0,0,b.as_mut_ptr())};
    if hr<0{return Err(format!("Program Files: {hr:#x}"));}
    let end=b.iter().position(|&c|c==0).ok_or("invalid Program Files")?;
    if end==0{return Err("empty Program Files".into());}
    Ok(std::ffi::OsString::from_wide(&b[..end]).into())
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
// PawnIO API: https://github.com/namazso/PawnIO.Modules/wiki/Using-PawnIO-Modules
// Only fixed thermal reads; never expose arbitrary registers or module calls via IPC.
type Open=unsafe extern "system" fn(*mut H)->i32;
type Load=unsafe extern "system" fn(H,*const u8,usize)->i32;
type Execute=unsafe extern "system" fn(H,*const u8,*const u64,usize,*mut u64,usize,*mut usize)->i32;
type Close=unsafe extern "system" fn(H)->i32;
#[derive(Clone,Copy)]
enum Cpu { Amd, Intel }
fn detect()->Result<Cpu,String>{
    use std::arch::x86_64::__cpuid;
    let a=__cpuid(0);
    let mut vendor=[0u8;12];
    vendor[..4].copy_from_slice(&a.ebx.to_le_bytes());
    vendor[4..8].copy_from_slice(&a.edx.to_le_bytes());
    vendor[8..].copy_from_slice(&a.ecx.to_le_bytes());
    if a.eax<1{return Err("CPUID unavailable".into());}
    let b=__cpuid(1);
    let base=(b.eax>>8)&15;
    let family=if base==15 {base+((b.eax>>20)&255)} else {base};
    if &vendor==b"AuthenticAMD" && matches!(family,0x17|0x19|0x1a) { return Ok(Cpu::Amd); }
    if &vendor==b"GenuineIntel" && matches!(family,6|0x13) && a.eax>=6 && __cpuid(6).eax&(1<<6)!=0 { return Ok(Cpu::Intel); }
    Err(format!("Unsupported CPU family {family:#x} or package thermal sensor not exposed"))
}
struct Pawn { h:H, close:Close, execute:Execute, _lib:Library, cpu:Cpu, pci:Option<Handle> }
impl Drop for Pawn {fn drop(&mut self){unsafe{(self.close)(self.h);}}}
struct PciLock(H);
impl Drop for PciLock {fn drop(&mut self){unsafe{ReleaseMutex(self.0);}}}
impl Pawn {
    fn open(dir:&Path)->Result<Self,String>{unsafe{
        let cpu=detect()?;
        let name=match cpu {Cpu::Amd=>"AMDFamily17.bin",Cpu::Intel=>"IntelMSR.bin"};
        let blob=std::fs::read(dir.join(name)).map_err(|e|format!("{name}: {e}"))?;
        if blob.is_empty()||blob.len()>65536{return Err("Unexpected module size".into());}
        let dll=program_files()?.join("PawnIO").join("PawnIOLib.dll");
        let lib=Library(LoadLibraryExW(wide(dll.as_os_str()).as_ptr(),0,0x100|0x800));
        if lib.0==0{return Err(format!("PawnIOLib: {}",io::Error::last_os_error()));}
        macro_rules! resolve {($name:literal,$ty:ty)=>{{
            let p=GetProcAddress(lib.0,concat!($name,"\0").as_ptr());
            if p.is_null(){return Err(format!("Missing PawnIO export {}",$name));}
            std::mem::transmute::<*const c_void,$ty>(p)
        }}}
        let open=resolve!("pawnio_open",Open);
        let load=resolve!("pawnio_load",Load);
        let execute=resolve!("pawnio_execute",Execute);
        let close=resolve!("pawnio_close",Close);
        let pci=match cpu {
            Cpu::Amd=>{let h=CreateMutexW(ptr::null(),0,wide(r"Global\Access_PCI".as_ref()).as_ptr());
                if h==0{return Err(format!("Access_PCI mutex: {}",io::Error::last_os_error()));} Some(Handle(h))},
            Cpu::Intel=>None,
        };
        let mut h=0;
        let hr=open(&mut h);
        if hr<0||h==0||h== -1{return Err(format!("PawnIO open: {hr:#x}"));}
        let p=Self{h,close,execute,_lib:lib,cpu,pci};
        let hr=load(h,blob.as_ptr(),blob.len());
        if hr<0{return Err(format!("PawnIO module load: {hr:#x}"));}
        Ok(p)
    }}
    fn read_word(&self,name:&[u8],address:u64)->Option<u64>{
        let mut value=0u64;let mut count=0usize;
        let hr=unsafe{(self.execute)(self.h,name.as_ptr(),&address,1,&mut value,1,&mut count)};
        (hr==0&&count==1).then_some(value)
    }
    fn temperature(&self)->Option<f64>{
        let value=match self.cpu {
            Cpu::Amd=>{
                let h=self.pci.as_ref()?.0;
                match unsafe{WaitForSingleObject(h,500)} {0|0x80=>{},_=>return None}
                let _lock=PciLock(h);
                let raw=self.read_word(b"ioctl_read_smn\0",0x59800)? as u32;
                if raw==u32::MAX||raw==0{return None;}
                // AMD package control temperature (Tctl), with thermal range decoding.
                // Early Ryzen parts can have a product-specific Tctl offset; do not label it Tdie.
                let adjust=if raw&(1<<19)!=0 || raw&0x30000==0x30000 {49.0} else {0.0};
                f64::from(raw>>21)*0.125-adjust
            }
            Cpu::Intel=>{
                let target=self.read_word(b"ioctl_read_msr\0",0x1a2)?;
                let status=self.read_word(b"ioctl_read_msr\0",0x1b1)?;
                if status&(1<<31)==0{return None;}
                let tj=((target>>16)&255) as f64;
                if !(60.0..=125.0).contains(&tj){return None;}
                tj-((status>>16)&127) as f64
            }
        };
        (value.is_finite()&&value>0.0&&value<=125.0).then_some(value)
    }
}
fn run(dir:&Path)->Result<(),String>{unsafe{
    let h=CreateMutexW(ptr::null(),1,wide(MUTEX.as_ref()).as_ptr());
    let error=GetLastError();
    if h==0{return Err(format!("mutex: {error}"));}
    let _mutex=Handle(h);
    if error==183{return Err("collector already running".into());}
    let pawn=Pawn::open(dir)?;
    let h=CreateFileMappingW(-1,ptr::null(),4,0,SIZE as u32,wide(MAP.as_ref()).as_ptr());
    if h==0{return Err(format!("mapping: {}",io::Error::last_os_error()));}
    let map=Handle(h);
    let view=View(MapViewOfFile(map.0,2,0,0,SIZE));
    if view.0.is_null(){std::mem::forget(view);return Err(format!("map view: {}",io::Error::last_os_error()));}
    // Publish invalid immediately rather than exposing stale data from a previous writer.
    publish(&view,None);
    loop {
        publish(&view,pawn.temperature());
        std::thread::sleep(Duration::from_millis(1100));
    }
}}
fn main(){
    let Ok(exe)=std::env::current_exe() else {std::process::exit(1)};
    let dir=exe.parent().expect("exe directory");
    if let Err(e)=run(dir){let _=std::fs::write(dir.join("rust-sensors-error.txt"),e);std::process::exit(1)}
}
