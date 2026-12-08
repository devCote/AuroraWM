//! Core Audio, on the popup/UI thread only. No resident COM objects.
use std::{ffi::c_void, ptr::{null, null_mut}};
type P = *mut c_void;
#[repr(C)] struct Guid { a:u32,b:u16,c:u16,d:[u8;8] }
const fn guid(x:u128)->Guid{Guid{a:(x>>96) as u32,b:(x>>80) as u16,c:(x>>64) as u16,d:(x as u64).to_be_bytes()}}
const ENUM_CLASS:Guid=guid(0xbcde0395_e52f_467c_8e3d_c4579291692e);
const ENUM_IID:Guid=guid(0xa95664d2_9614_4f35_a746_de8db63617e6);
const VOLUME_IID:Guid=guid(0x5cdf2c82_841e_4546_9722_0cf74078229a);
const POLICY_CLASS:Guid=guid(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
const POLICY_IID:Guid=guid(0xf8679f50_850a_41cf_9c72_430f290290c8);
#[repr(C)] struct Key {fmt:Guid,pid:u32}
const FRIENDLY:Key=Key{fmt:guid(0xa45c254e_df1c_4efd_8020_67d146a850e0),pid:14};
// PROPVARIANT on Win64: 24 bytes, 8-byte alignment; VT_LPWSTR pointer at +8.
#[repr(C,align(8))] struct Variant {vt:u16,reserved:[u16;3],data:[usize;2]}
#[link(name="ole32")] extern "system" {
 fn CoInitializeEx(res:P,flags:u32)->i32; fn CoUninitialize();
 fn CoCreateInstance(clsid:*const Guid,outer:P,ctx:u32,iid:*const Guid,out:*mut P)->i32;
 fn CoTaskMemFree(p:P); fn PropVariantClear(v:*mut Variant)->i32;
}
struct Com(bool);
impl Com{unsafe fn init()->Result<Self,String>{let hr=CoInitializeEx(null_mut(),2);if hr>=0{Ok(Self(true))}else if hr as u32==0x80010106{Ok(Self(false))}else{Err(err(hr))}}}
impl Drop for Com{fn drop(&mut self){if self.0{unsafe{CoUninitialize()}}}}
fn err(hr:i32)->String{format!("Audio error 0x{:08X}",hr as u32)}
fn check(hr:i32)->Result<(),String>{if hr<0{Err(err(hr))}else{Ok(())}}
struct Obj(P);
impl Obj{
 unsafe fn from(hr:i32,p:P)->Result<Self,String>{check(hr)?;if p.is_null(){Err("Audio interface unavailable".into())}else{Ok(Self(p))}}
 unsafe fn create(class:&Guid,iid:&Guid)->Result<Self,String>{let mut p=null_mut();let hr=CoCreateInstance(class,null_mut(),23,iid,&mut p);Self::from(hr,p)}
 unsafe fn slot(&self,n:usize)->P{*(*(self.0 as *const *const P)).add(n)}
}
impl Drop for Obj{fn drop(&mut self){unsafe{let f:unsafe extern "system" fn(P)->u32=std::mem::transmute(self.slot(2));f(self.0);}}}
unsafe fn utf16(p:*const u16)->String{if p.is_null(){return String::new()}let mut n=0;while n<32768&&*p.add(n)!=0{n+=1}String::from_utf16_lossy(std::slice::from_raw_parts(p,n))}
unsafe fn id(dev:&Obj)->Result<String,String>{let f:unsafe extern "system" fn(P,*mut *mut u16)->i32=std::mem::transmute(dev.slot(5));let mut p=null_mut();check(f(dev.0,&mut p))?;let s=utf16(p);CoTaskMemFree(p.cast());Ok(s)}
unsafe fn name(dev:&Obj)->Result<String,String>{let f:unsafe extern "system" fn(P,u32,*mut P)->i32=std::mem::transmute(dev.slot(4));let mut p=null_mut();let store=Obj::from(f(dev.0,0,&mut p),p)?;let f:unsafe extern "system" fn(P,*const Key,*mut Variant)->i32=std::mem::transmute(store.slot(5));let mut v:Variant=std::mem::zeroed();let hr=f(store.0,&FRIENDLY,&mut v);let s=if hr>=0&&v.vt==31{utf16(v.data[0] as *const u16)}else{String::new()};PropVariantClear(&mut v);check(hr)?;Ok(s)}
unsafe fn default_dev(en:&Obj)->Result<Obj,String>{let f:unsafe extern "system" fn(P,i32,i32,*mut P)->i32=std::mem::transmute(en.slot(4));let mut p=null_mut();Obj::from(f(en.0,0,1,&mut p),p)}
unsafe fn endpoint(dev:&Obj)->Result<Obj,String>{let f:unsafe extern "system" fn(P,*const Guid,u32,P,*mut P)->i32=std::mem::transmute(dev.slot(3));let mut p=null_mut();Obj::from(f(dev.0,&VOLUME_IID,23,null_mut(),&mut p),p)}
#[derive(Clone,Default)] pub(super) struct Device{pub id:String,pub name:String}
#[derive(Default)] pub(super) struct State{pub devices:Vec<Device>,pub active:String,pub level:Option<f32>,pub muted:bool}
pub(super) fn read()->Result<State,String>{unsafe{
 let _com=Com::init()?;let en=Obj::create(&ENUM_CLASS,&ENUM_IID)?;
 let mut state=State::default();if let Ok(dev)=default_dev(&en){state.active=id(&dev)?;if let Ok(v)=endpoint(&dev){let get:unsafe extern "system" fn(P,*mut f32)->i32=std::mem::transmute(v.slot(9));let mut n=0.;if get(v.0,&mut n)>=0&&n.is_finite(){state.level=Some(n.clamp(0.,1.));}let get:unsafe extern "system" fn(P,*mut i32)->i32=std::mem::transmute(v.slot(15));let mut muted=0;if get(v.0,&mut muted)>=0{state.muted=muted!=0;}}}
 let f:unsafe extern "system" fn(P,i32,u32,*mut P)->i32=std::mem::transmute(en.slot(3));let mut p=null_mut();let col=Obj::from(f(en.0,0,1,&mut p),p)?;
 let count:unsafe extern "system" fn(P,*mut u32)->i32=std::mem::transmute(col.slot(3));let item:unsafe extern "system" fn(P,u32,*mut P)->i32=std::mem::transmute(col.slot(4));let mut n=0;check(count(col.0,&mut n))?;
 for i in 0..n.min(128){let mut p=null_mut();if let Ok(dev)=Obj::from(item(col.0,i,&mut p),p){if let Ok(id)=id(&dev){let name=name(&dev).ok().filter(|s|!s.is_empty()).unwrap_or_else(||id.clone());state.devices.push(Device{id,name});}}}
 Ok(state)
}}
pub(super) fn set_volume(level:f32)->Result<(),String>{unsafe{let _com=Com::init()?;let en=Obj::create(&ENUM_CLASS,&ENUM_IID)?;let dev=default_dev(&en)?;let v=endpoint(&dev)?;let f:unsafe extern "system" fn(P,f32,*const Guid)->i32=std::mem::transmute(v.slot(7));check(f(v.0,level.clamp(0.,1.),null()))}}
pub(super) fn set_mute(muted:bool)->Result<(),String>{unsafe{let _com=Com::init()?;let en=Obj::create(&ENUM_CLASS,&ENUM_IID)?;let dev=default_dev(&en)?;let v=endpoint(&dev)?;let f:unsafe extern "system" fn(P,i32,*const Guid)->i32=std::mem::transmute(v.slot(14));check(f(v.0,muted as i32,null()))}}
// Windows has no public default-endpoint setter. Use IPolicyConfig only on explicit user click.
// No change to the communications role; fallback to Sound settings if the interface is absent.
pub(super) fn select(id:&str)->Result<(),String>{unsafe{let _com=Com::init()?;let p=Obj::create(&POLICY_CLASS,&POLICY_IID)?;let f:unsafe extern "system" fn(P,*const u16,i32)->i32=std::mem::transmute(p.slot(13));let w:Vec<u16>=id.encode_utf16().chain(Some(0)).collect();check(f(p.0,w.as_ptr(),1))?;check(f(p.0,w.as_ptr(),0))}}
#[cfg(test)] mod tests{use super::*;#[test]fn abi(){assert_eq!(std::mem::size_of::<Guid>(),16);assert_eq!(std::mem::size_of::<Key>(),20);assert_eq!(std::mem::size_of::<Variant>(),24);assert_eq!(std::mem::align_of::<Variant>(),8);}}
