//! Small native, owner-drawn popups. They exist only while open.
use super::*;

const WM_LBUTTONDOWN:u32=0x201;const WM_MOUSEMOVE:u32=0x200;const WM_CAPTURECHANGED:u32=0x215;const WM_MOUSEWHEEL:u32=0x20a;
#[repr(C)] #[derive(Default)] struct Point{x:i32,y:i32}
#[link(name="user32")] extern "system"{
 fn GetCursorPos(p:*mut Point)->i32;fn GetAsyncKeyState(vk:i32)->i16;
 fn SetCapture(h:H)->H;fn ReleaseCapture()->i32;fn SetWindowRgn(h:H,r:H,redraw:i32)->i32;
}
#[link(name="gdi32")] extern "system"{fn CreateRoundRectRgn(l:i32,t:i32,r:i32,b:i32,ew:i32,eh:i32)->H;}
#[derive(Clone,Copy,PartialEq)] pub(super) enum Kind{Settings,Power,Tray}
#[derive(Clone)] enum Action{Wifi,WifiToggle,WifiScan,WifiBack,MoreWifi,WifiNetwork(native_network::Network),WifiPrev,WifiNext,TrayItem(native_tray::Item),TrayRefresh,TrayPrev,TrayNext,Bluetooth,Airplane,Accessibility,Vpn,Energy,More,Sound,Mute,Device(String),Power(u8),Confirm,Cancel,Prev,Next}
struct Popup{network:Option<native_network::Worker>,net:native_network::Status,wifi_view:bool,net_page:usize,tray:Option<native_tray::Worker>,tray_state:native_tray::Status,tray_page:usize,hover:String,hwnd:H,kind:Kind,fonts:[H;4],audio:audio::State,error:String,zones:Vec<(Rect,Action)>,drag:bool,confirm:Option<u8>,page:usize,last:Instant,opened:Instant}
thread_local!{static POP:RefCell<Option<Popup>>=const{RefCell::new(None)};}
const PANEL:u32=0x1d1613;const BORDER:u32=0x362823;const TILE:u32=0x302723;
const PWIDTH:i32=400;const PHEIGHT:i32=450;
const SLIDER:Rect=Rect{left:51,top:188,right:346,bottom:222};
const POWER_ROWS:[(&str,u8);6]=[("Lock",1),("Sleep",3),("Hibernate",4),("Sign out",2),("Restart",5),("Shut down",6)];
fn refresh(p:&mut Popup){match audio::read(){Ok(a)=>{p.audio=a;p.error.clear();},Err(e)=>{p.audio=audio::State::default();p.error=e;}}p.last=Instant::now();}
pub(super) unsafe fn close(){let h=POP.with(|p|p.try_borrow().ok().and_then(|s|s.as_ref().map(|p|p.hwnd)));if let Some(h)=h{DestroyWindow(h);}}
pub(super) unsafe fn open(owner:H,x:i32,kind:Kind,fonts:[H;4]){
 let same=POP.with(|p|p.borrow().as_ref().is_some_and(|p|p.kind==kind));close();if same{return}
 let class=wide("GlazeUltraDarkPopup2C");let instance=GetModuleHandleW(std::ptr::null());
 let wc=WndClass{style:0,proc:Some(proc),cls_extra:0,wnd_extra:0,instance,icon:0,cursor:LoadCursorW(0, 32512usize as *const u16),brush:0,menu:std::ptr::null(),name:class.as_ptr()};
 // Re-registering the same class on later opens is harmless (ERROR_CLASS_ALREADY_EXISTS).
 RegisterClassW(&wc);
 let mut anchor=Rect::default();if GetWindowRect(owner,&mut anchor)==0{return}
 let (width,height)=match kind{Kind::Settings=>(PWIDTH,PHEIGHT),Kind::Power=>(268,300),Kind::Tray=>(320,300)};
 let left=(anchor.left+x-width/2).clamp(anchor.left,(anchor.right-width).max(anchor.left));
 let h=CreateWindowExW(0x00000008|0x00000080|0x08000000,class.as_ptr(),wide("AuroraWM Popup").as_ptr(),0x80000000,left,anchor.bottom,width,height,owner,0,instance,std::ptr::null_mut());if h==0{return}
 let mut p=Popup{network:if kind==Kind::Settings{Some(native_network::Worker::new())}else{None},net:native_network::Status::default(),wifi_view:false,net_page:0,tray:if kind==Kind::Tray{Some(native_tray::Worker::new())}else{None},tray_state:native_tray::Status::default(),tray_page:0,hover:String::new(),hwnd:h,kind,fonts,audio:audio::State::default(),error:String::new(),zones:Vec::new(),drag:false,confirm:None,page:0,last:Instant::now(),opened:Instant::now()};
 if kind==Kind::Settings{refresh(&mut p);}
 POP.with(|s|*s.borrow_mut()=Some(p));
 let region=CreateRoundRectRgn(0,0,width+1,height+1,16,16);if region!=0&&SetWindowRgn(h,region,0)==0{DeleteObject(region);}
 ShowWindow(h,4);SetTimer(h,1,50,None);InvalidateRect(h,std::ptr::null(),0);
}
unsafe fn button(p:&mut Popup,dc:H,r:Rect,label:&str,act:Action,active:bool){
 rounded(dc,r,if active{rgb(22,54,64)}else{TILE},BORDER,8);text(dc,rect(r.left+8,r.top,r.right-8,r.bottom),label,p.fonts[0],if active{GREEN}else{FG},1);p.zones.push((r,act));
}
unsafe fn line(dc:H,x:i32,y:i32,r:i32){fill(dc,rect(x,y,r,y+1),BORDER);}
unsafe fn draw_settings(p:&mut Popup,dc:H){
 text(dc,rect(16,9,384,36),"Quick settings",p.fonts[0],FG,0);
 if p.wifi_view{draw_wifi(p,dc);return}
 // Wi-Fi opens the native network list; Bluetooth requests a real radio change.
 for (i,(label,act)) in [("Wi-Fi",Action::Wifi),("BT",Action::Bluetooth),("Airplane ↗",Action::Airplane),("Access ↗",Action::Accessibility),("Proton VPN",Action::Vpn),("Energy ↗",Action::Energy)].into_iter().enumerate(){
  let x=16+(i%3) as i32*124;let y=44+(i/3) as i32*52;
  let r=rect(x,y,x+116,y+44);let active=match i{0=>p.net.wifi==Some(true),1=>p.net.bluetooth==Some(true),_=>false};rounded(dc,r,if active{rgb(22,54,64)}else{TILE},BORDER,8);let ic=match i{0=>Icon::Wifi,1=>Icon::Bluetooth,2=>Icon::Airplane,3=>Icon::Access,4=>Icon::Shield,_=>Icon::Leaf};icon(dc,rect(x+5,y,x+29,y+44),ic,if active{GREEN}else{0xc6c6c6});text(dc,rect(x+32,y,x+114,y+44),label,p.fonts[0],if active{GREEN}else{FG},0);p.zones.push((r,act));
 }
 line(dc,16,157,384);
 text(dc,rect(16,160,384,184),"Output volume",p.fonts[0],MUTED,0);
 icon(dc,rect(14,188,46,222),Icon::Volume,if p.audio.muted{MUTED}else{FG});p.zones.push((rect(12,188,48,222),Action::Mute));
 fill(dc,rect(SLIDER.left,203,SLIDER.right,207),BORDER);
 if let Some(v)=p.audio.level{let x=SLIDER.left+((SLIDER.right-SLIDER.left) as f32*v).round() as i32;fill(dc,rect(SLIDER.left,203,x,207),GREEN);fill(dc,rect(x-4,199,x+4,211),GREEN);text(dc,rect(350,188,391,222),&format!("{}%",(v*100.).round() as u32),p.fonts[0],FG,2);}else{text(dc,rect(350,188,391,222),"--%",p.fonts[0],MUTED,2);}
 line(dc,16,230,384);text(dc,rect(16,234,384,258),"Output device",p.fonts[0],MUTED,0);
 let page_size=3;let max_page=p.audio.devices.len().saturating_sub(1)/page_size;p.page=p.page.min(max_page);
 let devices:Vec<_>=p.audio.devices.iter().skip(p.page*page_size).take(page_size).cloned().collect();
 if devices.is_empty(){text(dc,rect(16,264,384,300),"No active output devices",p.fonts[0],MUTED,0);}
 for (i,d) in devices.iter().enumerate(){let y=260+i as i32*31;let r=rect(16,y,384,y+28);let active=d.id==p.audio.active;rounded(dc,r,if active{rgb(22,54,64)}else{TILE},BORDER,8);text(dc,rect(24,y,44,y+28),if active{"●"}else{"○"},p.fonts[0],if active{GREEN}else{MUTED},1);text(dc,rect(50,y,376,y+28),&d.name,p.fonts[0],FG,0);p.zones.push((r,Action::Device(d.id.clone())));}
 if max_page>0{button(p,dc,rect(16,357,48,382),"‹",Action::Prev,false);button(p,dc,rect(52,357,84,382),"›",Action::Next,false);text(dc,rect(90,357,175,382),&format!("{}/{}",p.page+1,max_page+1),p.fonts[0],MUTED,0);}
 let status=if !p.error.is_empty(){&p.error}else if !p.net.error.is_empty(){&p.net.error}else{&p.net.message};if !status.is_empty(){text(dc,rect(16,383,384,410),status,p.fonts[0],rgb(235,172,110),0);}
 button(p,dc,rect(16,414,188,441),"Windows controls",Action::More,false);button(p,dc,rect(196,414,384,441),"Sound settings",Action::Sound,false);
}

unsafe fn draw_wifi(p:&mut Popup,dc:H){
 button(p,dc,rect(16,9,60,39),"‹",Action::WifiBack,false);text(dc,rect(70,9,380,39),"Wi-Fi networks",p.fonts[0],FG,0);
 let label=match p.net.wifi{Some(true)=>"Wi-Fi: ON",Some(false)=>"Wi-Fi: OFF",None=>"Wi-Fi: unknown"};
 button(p,dc,rect(16,47,190,81),label,Action::WifiToggle,p.net.wifi==Some(true));button(p,dc,rect(198,47,384,81),"Scan / refresh",Action::WifiScan,false);
 let max=p.net.networks.len().saturating_sub(1)/6;p.net_page=p.net_page.min(max);
 let rows:Vec<_>=p.net.networks.iter().skip(p.net_page*6).take(6).cloned().collect();
 for (i,n) in rows.into_iter().enumerate(){let y=91+i as i32*45;let r=rect(16,y,384,y+41);rounded(dc,r,if n.connected{rgb(22,54,64)}else{TILE},BORDER,8);icon(dc,rect(20,y,48,y+40),Icon::Wifi,if n.connected{GREEN}else{FG});text(dc,rect(54,y+1,325,y+22),&n.name,p.fonts[0],FG,0);let label=if n.connected{"Connected · click to disconnect"}else if !n.connectable{"Unavailable"}else if !n.profile.is_empty(){"Saved · click to connect"}else if n.secure{"Protected · add password in Windows"}else{"Open network · click to connect"};text(dc,rect(54,y+21,360,y+39),label,p.fonts[3],MUTED,0);text(dc,rect(325,y+1,378,y+22),&format!("{}%",n.signal),p.fonts[0],GREEN,2);p.zones.push((r,Action::WifiNetwork(n)));}
 if p.net.networks.is_empty(){text(dc,rect(16,98,384,132),if p.net.wifi==Some(false){"Wi-Fi is off"}else{"No networks reported yet"},p.fonts[0],MUTED,0);}
 button(p,dc,rect(16,365,48,393),"‹",Action::WifiPrev,false);button(p,dc,rect(52,365,84,393),"›",Action::WifiNext,false);text(dc,rect(92,365,200,393),&format!("{}/{}",p.net_page+1,max+1),p.fonts[0],MUTED,0);
 let status=if p.net.error.is_empty(){&p.net.message}else{&p.net.error};text(dc,rect(16,395,384,417),status,p.fonts[3],if p.net.error.is_empty(){MUTED}else{WARM},0);
 button(p,dc,rect(16,420,384,445),"Windows Wi-Fi settings / new passwords ↗",Action::MoreWifi,false);
}
unsafe fn draw_tray(p:&mut Popup,dc:H){
 text(dc,rect(16,9,224,36),"System tray",p.fonts[0],FG,0);button(p,dc,rect(228,9,304,36),"Refresh",Action::TrayRefresh,false);
 let max=p.tray_state.items.len().saturating_sub(1)/12;p.tray_page=p.tray_page.min(max);
 let rows:Vec<_>=p.tray_state.items.iter().skip(p.tray_page*12).take(12).cloned().collect();
 for(i,item)in rows.into_iter().enumerate(){let x=16+(i%4)as i32*73;let y=44+(i/4)as i32*62;let r=rect(x,y,x+68,y+58);rounded(dc,r,TILE,BORDER,8);DrawIconEx(dc,x+22,y+7,item.icon(),24,24,0,0,3);text(dc,rect(x+3,y+34,x+65,y+55),&item.name,p.fonts[3],FG,1);p.zones.push((r,Action::TrayItem(item)));}
 if p.tray_state.items.is_empty(){text(dc,rect(16,50,304,85),"No live icons returned by Explorer",p.fonts[0],MUTED,0);}
 let msg=if !p.tray_state.error.is_empty(){&p.tray_state.error}else{&p.hover};text(dc,rect(16,232,304,256),msg,p.fonts[3],MUTED,0);
 button(p,dc,rect(16,263,48,291),"‹",Action::TrayPrev,false);button(p,dc,rect(52,263,84,291),"›",Action::TrayNext,false);text(dc,rect(92,263,304,291),&format!("{}/{} · {} icons",p.tray_page+1,max+1,p.tray_state.items.len()),p.fonts[0],MUTED,0);
}
unsafe fn proton()->Result<(),String>{let mut paths=Vec::new();for var in ["ProgramFiles","ProgramFiles(x86)"]{if let Some(root)=std::env::var_os(var){let root=std::path::PathBuf::from(root);for rel in [r"Proton\VPN\ProtonVPN.Launcher.exe",r"Proton\VPN\ProtonVPN.exe",r"Proton Technologies\ProtonVPN\ProtonVPN.exe"]{paths.push(root.join(rel));}}}for path in paths{if path.is_file(){let target=wide(&path.to_string_lossy());let verb=wide("open");let result=ShellExecuteW(0,verb.as_ptr(),target.as_ptr(),std::ptr::null(),std::ptr::null(),1);return if result>32{Ok(())}else{Err(format!("Proton launcher error {result}"))}}}Err("Proton VPN launcher not found in Program Files".into())}

unsafe fn draw_power(p:&mut Popup,dc:H){
 text(dc,rect(16,10,252,39),"Power",p.fonts[0],FG,0);line(dc,16,42,252);
 if let Some(a)=p.confirm{let name=POWER_ROWS.iter().find(|r|r.1==a).map(|r|r.0).unwrap_or("Action");text(dc,rect(16,64,252,96),&format!("Confirm {name}?"),p.fonts[0],FG,0);text(dc,rect(16,104,252,137),"Save your work first.",p.fonts[0],MUTED,0);button(p,dc,rect(16,178,128,216),"Cancel",Action::Cancel,false);button(p,dc,rect(136,178,252,216),"Confirm",Action::Confirm,true);return}
 for (i,(name,a)) in POWER_ROWS.iter().enumerate(){let y=49+i as i32*39;let r=rect(12,y,256,y+34);rounded(dc,r,TILE,BORDER,8);let ic=match a{1=>Icon::Lock,3|4=>Icon::Moon,2=>Icon::Logout,5=>Icon::Restart,_=>Icon::Power};icon(dc,rect(19,y,51,y+34),ic,FG);text(dc,rect(59,y,248,y+34),name,p.fonts[0],FG,0);p.zones.push((r,Action::Power(*a)));}
}
unsafe fn draw(h:H,p:&mut Popup){let mut ps:Paint=std::mem::zeroed();let dc=BeginPaint(h,&mut ps);let mut r=Rect::default();GetClientRect(h,&mut r);if dc==0||r.right<=0||r.bottom<=0{EndPaint(h,&ps);return}let mem=CreateCompatibleDC(dc);let bmp=if mem!=0{CreateCompatibleBitmap(dc,r.right,r.bottom)}else{0};let d=if mem!=0&&bmp!=0{mem}else{dc};let old=if d==mem{SelectObject(mem,bmp)}else{0};fill(d,r,BORDER);fill(d,rect(1,1,r.right-1,r.bottom-1),PANEL);p.zones.clear();match p.kind{Kind::Settings=>draw_settings(p,d),Kind::Power=>draw_power(p,d),Kind::Tray=>draw_tray(p,d)};if d==mem{BitBlt(dc,0,0,r.right,r.bottom,mem,0,0,0x00cc0020);SelectObject(mem,old);}if bmp!=0{DeleteObject(bmp);}if mem!=0{DeleteDC(mem);}EndPaint(h,&ps);}
unsafe fn slide(p:&mut Popup,x:i32){if p.audio.level.is_none(){return}let v=((x-SLIDER.left) as f32/(SLIDER.right-SLIDER.left) as f32).clamp(0.,1.);if p.audio.level.is_some_and(|old|(old-v).abs()<0.005){return}match audio::set_volume(v){Ok(())=>p.audio.level=Some(v),Err(e)=>p.error=e};InvalidateRect(p.hwnd,std::ptr::null(),0);}
unsafe fn perform(h:H,a:Action){
 match a{
 Action::MoreWifi|Action::Airplane|Action::Accessibility|Action::Energy|Action::Sound=>{let uri=match a{Action::MoreWifi=>"ms-settings:network-wifi",Action::Airplane=>"ms-settings:network-airplanemode",Action::Accessibility=>"ms-settings:easeofaccess",Action::Energy=>"ms-settings:powersleep",_=>"ms-settings:sound"};close();launch_item(0,uri,"");},
 Action::Vpn=>{match proton(){Ok(())=>close(),Err(e)=>{POP.with(|s|if let Some(p)=s.borrow_mut().as_mut(){p.error=e;});InvalidateRect(h,std::ptr::null(),0);}}},
 Action::More=>{close();win_key(0x41);},
 Action::Power(1)=>{close();LockWorkStation();},
 Action::Confirm=>{let action=POP.with(|s|s.borrow().as_ref().and_then(|p|p.confirm));close();match action{Some(2)=>launch_item(0,"shutdown.exe","/l"),Some(3)=>{SetSuspendState(0,0,0);},Some(4)=>launch_item(0,"shutdown.exe","/h"),Some(5)=>launch_item(0,"shutdown.exe","/r /t 0"),Some(6)=>launch_item(0,"shutdown.exe","/s /t 0"),_=>{}}},
 other=>{POP.with(|s|if let Ok(mut slot)=s.try_borrow_mut(){if let Some(p)=slot.as_mut(){match other{
 Action::Wifi=>{p.wifi_view=true;p.net_page=0;if let Some(n)=&p.network{n.send(native_network::Request::Scan);}},Action::WifiBack=>p.wifi_view=false,
 Action::WifiToggle|Action::WifiScan|Action::Bluetooth|Action::WifiNetwork(_)=>{let req=match other{Action::WifiToggle=>native_network::Request::Wifi,Action::WifiScan=>native_network::Request::Scan,Action::Bluetooth=>native_network::Request::Bluetooth,Action::WifiNetwork(n)=>native_network::Request::Connect(n),_=>unreachable!()};if let Some(n)=&p.network{if n.send(req){p.net.message="Working…".into();p.net.error.clear();}else{p.net.error="Request queue busy".into();}}},
 Action::WifiPrev=>p.net_page=p.net_page.saturating_sub(1),Action::WifiNext=>p.net_page+=1,
 Action::TrayItem(i)=>{if let Some(t)=&p.tray{t.send(Some(i));}},Action::TrayRefresh=>{if let Some(t)=&p.tray{t.send(None);}},Action::TrayPrev=>p.tray_page=p.tray_page.saturating_sub(1),Action::TrayNext=>p.tray_page+=1,
 Action::Power(a)=>p.confirm=Some(a),Action::Cancel=>p.confirm=None,Action::Prev=>p.page=p.page.saturating_sub(1),Action::Next=>p.page+=1,Action::Mute=>{let result=audio::set_mute(!p.audio.muted);refresh(p);if let Err(e)=result{p.error=e;}},Action::Device(id)=>{let result=audio::select(&id);refresh(p);if let Err(e)=result{p.error=e;}},_=>{}}}});InvalidateRect(h,std::ptr::null(),0);}
 }
}
unsafe extern "system" fn proc(h:H,m:u32,w:usize,l:isize)->isize{std::panic::catch_unwind(||unsafe{match m{
 WM_MOUSEACTIVATE=>3,
 WM_CLOSE=>{DestroyWindow(h);0},
 WM_DESTROY=>{KillTimer(h,1);POP.with(|s|if let Ok(mut p)=s.try_borrow_mut(){p.take();});0},
 WM_PAINT=>{let ok=POP.with(|s|if let Ok(mut slot)=s.try_borrow_mut(){if let Some(p)=slot.as_mut(){draw(h,p);return true}false}else{false});if ok{0}else{DefWindowProcW(h,m,w,l)}},
 WM_TIMER=>{let dismiss=POP.with(|s|if let Ok(mut slot)=s.try_borrow_mut(){if let Some(p)=slot.as_mut(){if GetAsyncKeyState(0x1b)<0{return true}if p.opened.elapsed()>Duration::from_millis(250)&&GetAsyncKeyState(1)<0&&!p.drag{let mut q=Point::default();let mut r=Rect::default();if GetCursorPos(&mut q)!=0&&GetWindowRect(h,&mut r)!=0&&!contains(r,q.x,q.y){return true}}if let Some(n)=&p.network{while let Ok(status)=n.rx.try_recv(){p.net=status;InvalidateRect(h,std::ptr::null(),0);}}if let Some(t)=&p.tray{while let Ok(status)=t.rx.try_recv(){p.tray_state=status;InvalidateRect(h,std::ptr::null(),0);}}if p.kind==Kind::Settings&&!p.wifi_view&&!p.drag&&p.last.elapsed()>Duration::from_secs(2){let prior=p.error.clone();refresh(p);if !prior.is_empty()&&p.error.is_empty(){p.error=prior;}InvalidateRect(h,std::ptr::null(),0);}}false}else{false});if dismiss{DestroyWindow(h);}0},
 WM_LBUTTONDOWN=>{let x=(l as u16 as i16) as i32;let y=((l>>16) as u16 as i16) as i32;let capture=POP.with(|s|if let Ok(mut slot)=s.try_borrow_mut(){if let Some(p)=slot.as_mut(){if p.kind==Kind::Settings&&!p.wifi_view&&contains(SLIDER,x,y)&&p.audio.level.is_some(){p.drag=true;slide(p,x);return true}}false}else{false});if capture{SetCapture(h);}0},
 WM_MOUSEMOVE=>{let x=(l as u16 as i16) as i32;let y=((l>>16) as u16 as i16) as i32;POP.with(|s|if let Ok(mut slot)=s.try_borrow_mut(){if let Some(p)=slot.as_mut(){if p.drag{slide(p,x);}else if p.kind==Kind::Tray{let hover=p.zones.iter().find_map(|(r,a)|if contains(*r,x,y){if let Action::TrayItem(i)=a{Some(i.tip.clone())}else{None}}else{None}).unwrap_or_default();if hover!=p.hover{p.hover=hover;InvalidateRect(h,std::ptr::null(),0);}}}});0},
 WM_CAPTURECHANGED=>{POP.with(|s|if let Ok(mut slot)=s.try_borrow_mut(){if let Some(p)=slot.as_mut(){p.drag=false;}});0},
 WM_LBUTTONUP=>{let x=(l as u16 as i16) as i32;let y=((l>>16) as u16 as i16) as i32;let(drag,a)=POP.with(|s|{let Ok(mut slot)=s.try_borrow_mut()else{return (false,None)};let Some(p)=slot.as_mut()else{return (false,None)};if p.drag{p.drag=false;slide(p,x);return (true,None)}(false,p.zones.iter().find(|(r,_)|contains(*r,x,y)).map(|(_,a)|a.clone()))});if drag{ReleaseCapture();}else if let Some(a)=a{perform(h,a);}0},
 WM_MOUSEWHEEL=>{let up=((w>>16) as u16 as i16)>0;POP.with(|s|if let Ok(mut slot)=s.try_borrow_mut(){if let Some(p)=slot.as_mut(){if p.kind==Kind::Settings&&!p.wifi_view{if let Some(v)=p.audio.level{let level=(v+if up{0.02}else{-0.02}).clamp(0.,1.);match audio::set_volume(level){Ok(())=>p.audio.level=Some(level),Err(e)=>p.error=e};InvalidateRect(h,std::ptr::null(),0);}}}});0},
 _=>DefWindowProcW(h,m,w,l)}}).unwrap_or_else(|_|unsafe{DefWindowProcW(h,m,w,l)})}
