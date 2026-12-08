//! Direct2D / DirectWrite renderer. All coordinates are physical pixels (96-DPI
//! render target); Windows does not resize a finished bitmap. Owned by bar thread.
use super::{Rect, Icon, H, theme, mix, rect};
use std::{cell::{Cell,RefCell}, collections::HashMap, time::{Duration,Instant}};
use windows::{core::{PCWSTR, Result}, Win32::{Foundation::RECT, Graphics::{
    Direct2D::{*, Common::*}, DirectWrite::*, Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM, Gdi::HDC,
}}};

const FONTS: [(&str, f32, i32);8] = [
    ("Inter",13.,500),("JetBrains Mono",20.,700),("JetBrains Mono",12.,600),("Inter",11.,400),
    ("Inter",10.,600),("JetBrains Mono",15.,700),("Inter",12.,500),("JetBrains Mono",11.,600),
];
type LayoutKey = (usize, String, i32, i32, u32);
// Physical coordinates, no quantization; identical geometry on cache hits.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct GeometryKey { curve: bool, len: u8, points: [(u32,u32);8] }
impl GeometryKey {
    fn new(curve:bool, points:&[D2D_POINT_2F])->Self {
        let mut k=Self{curve,len:points.len() as u8,points:[(0,0);8]};
        for (dst,pt) in k.points.iter_mut().zip(points){*dst=(pt.x.to_bits(),pt.y.to_bits());}
        k
    }
}
pub(super) struct Renderer {
    target: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
    write: IDWriteFactory,
    fonts: Vec<IDWriteTextFormat>,
    cache: RefCell<HashMap<LayoutKey, (IDWriteTextLayout,Instant)>>,
    last_prune: Cell<Instant>,
    paths: RefCell<HashMap<GeometryKey, ID2D1PathGeometry>>,
    // Keep both factories and the stroke style alive on the rendering thread.
    _factory: ID2D1Factory,
    stroke: ID2D1StrokeStyle,
}
fn color(c:u32)->D2D1_COLOR_F {D2D1_COLOR_F{r:(c&255)as f32/255.,g:((c>>8)&255)as f32/255.,b:((c>>16)&255)as f32/255.,a:1.}}
fn bounds(r:Rect)->D2D_RECT_F {D2D_RECT_F{left:r.left as f32,top:r.top as f32,right:r.right as f32,bottom:r.bottom as f32}}
fn point(x:f32,y:f32)->D2D_POINT_2F {D2D_POINT_2F{x,y}}
fn valid(r:Rect)->bool {r.right>r.left && r.bottom>r.top}
impl Renderer {
    pub(super) unsafe fn new()->Result<Self> {
        let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED,None)?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type:D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat:D2D1_PIXEL_FORMAT{format:DXGI_FORMAT_B8G8R8A8_UNORM,alphaMode:D2D1_ALPHA_MODE_IGNORE},
            dpiX:96.,dpiY:96.,usage:D2D1_RENDER_TARGET_USAGE_NONE,minLevel:D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let target=factory.CreateDCRenderTarget(&props)?;
        target.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
        let brush=target.CreateSolidColorBrush(&color(theme().island_background),None)?;
        let stroke=factory.CreateStrokeStyle(&D2D1_STROKE_STYLE_PROPERTIES{
            startCap:D2D1_CAP_STYLE_ROUND,endCap:D2D1_CAP_STYLE_ROUND,dashCap:D2D1_CAP_STYLE_ROUND,
            lineJoin:D2D1_LINE_JOIN_ROUND,miterLimit:1.,dashStyle:D2D1_DASH_STYLE_SOLID,dashOffset:0.,
        },None)?;
        let write:IDWriteFactory=DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let mut fonts=Vec::with_capacity(FONTS.len());
        let locale=super::wide("ru-RU");
        for (family,size,weight) in FONTS {
            let family=super::wide(family);
            let f=write.CreateTextFormat(PCWSTR(family.as_ptr()),None::<&IDWriteFontCollection>,DWRITE_FONT_WEIGHT(weight),DWRITE_FONT_STYLE_NORMAL,DWRITE_FONT_STRETCH_NORMAL,size,PCWSTR(locale.as_ptr()))?;
            f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            let ellipsis=write.CreateEllipsisTrimmingSign(&f)?;
            f.SetTrimming(&DWRITE_TRIMMING{granularity:DWRITE_TRIMMING_GRANULARITY_CHARACTER,delimiter:0,delimiterCount:0},&ellipsis)?;
            fonts.push(f);
        }
        Ok(Self{target,brush,write,fonts,cache:RefCell::new(HashMap::new()),last_prune:Cell::new(Instant::now()),paths:RefCell::new(HashMap::new()),_factory:factory,stroke})
    }
    pub(super) unsafe fn begin(&self,dc:H,r:Rect,clear_color:u32)->Result<()> {
        let area=RECT{left:r.left,top:r.top,right:r.right,bottom:r.bottom};
        let now=Instant::now();
        if now.duration_since(self.last_prune.get())>=Duration::from_secs(5){
            self.cache.borrow_mut().retain(|_,(_,used)|now.duration_since(*used)<Duration::from_secs(15));
            self.last_prune.set(now);
        }
        self.target.BindDC(HDC(dc),&area)?;
        self.target.BeginDraw();
        self.target.Clear(Some(&color(clear_color)));
        Ok(())
    }
    pub(super) unsafe fn end(&self)->Result<()> {self.target.EndDraw(None,None)}
    unsafe fn layout(&self,s:&str,font:usize,w:i32,h:i32,align:u32)->Result<IDWriteTextLayout>{
        let key=(font,s.to_owned(),w,h,align);
        let now=Instant::now();
        if let Some((v,used))=self.cache.borrow_mut().get_mut(&key){*used=now;return Ok(v.clone())}
        let data:Vec<u16>=s.encode_utf16().collect();
        let l=self.write.CreateTextLayout(&data,&self.fonts[font],w.max(1) as f32,h.max(1) as f32)?;
        l.SetTextAlignment(match align{1=>DWRITE_TEXT_ALIGNMENT_CENTER,2=>DWRITE_TEXT_ALIGNMENT_TRAILING,_=>DWRITE_TEXT_ALIGNMENT_LEADING})?;
        l.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let mut cache=self.cache.borrow_mut();
        if cache.len()>=128 {
            let oldest=cache.iter().min_by_key(|(_,(_,used))|*used).map(|(k,_)|k.clone());
            if let Some(k)=oldest{cache.remove(&k);}
        }
        cache.insert(key,(l.clone(),now));Ok(l)
    }
    unsafe fn path(&self,points:&[D2D_POINT_2F],curve:bool,cacheable:bool)->Result<ID2D1PathGeometry>{
        let key=GeometryKey::new(curve,points);
        if cacheable {if let Some(path)=self.paths.borrow().get(&key){return Ok(path.clone());}}
        let path=self._factory.CreatePathGeometry()?;
        let sink=path.Open()?;
        sink.BeginFigure(points[0],D2D1_FIGURE_BEGIN_HOLLOW);
        if curve {sink.AddBeziers(&[D2D1_BEZIER_SEGMENT{point1:points[1],point2:points[2],point3:points[3]}]);}
        else {sink.AddLines(&points[1..]);}
        sink.EndFigure(D2D1_FIGURE_END_OPEN);sink.Close()?;
        if cacheable {
            let mut paths=self.paths.borrow_mut();
            if paths.len()>=128 {paths.clear();}
            paths.insert(key,path.clone());
        }
        Ok(path)
    }
    unsafe fn brush(&self,c:u32){self.brush.SetColor(&color(c));}
    unsafe fn line(&self,a:D2D_POINT_2F,b:D2D_POINT_2F,width:f32){self.target.DrawLine(a,b,&self.brush,width,&self.stroke);}
    unsafe fn ellipse(&self,x:f32,y:f32,rx:f32,ry:f32,width:f32,filled:bool){
        let e=D2D1_ELLIPSE{point:point(x,y),radiusX:rx,radiusY:ry};
        if filled{self.target.FillEllipse(&e,&self.brush);}else{self.target.DrawEllipse(&e,&self.brush,width,&self.stroke);}
    }
}
pub(super) unsafe fn measure(d:&Renderer,s:&str,font:usize)->i32 {
    if s.is_empty(){return 0}
    if let Ok(l)=d.layout(s,font,8192,64,0){let mut m=DWRITE_TEXT_METRICS::default();if l.GetMetrics(&mut m).is_ok(){return m.widthIncludingTrailingWhitespace.ceil() as i32;}}
    // Layout creation errors should not cause negative or overlapping hit areas.
    (s.chars().count() as f32 * FONTS[font].1 * 0.6).ceil() as i32
}
pub(super) unsafe fn text(d:&Renderer,r:Rect,s:&str,font:usize,c:u32,align:u32){
    if !valid(r)||s.is_empty(){return}
    if let Ok(l)=d.layout(s,font,r.right-r.left,r.bottom-r.top,align){
        d.brush(c);d.target.DrawTextLayout(point(r.left as f32,r.top as f32),&l,&d.brush,D2D1_DRAW_TEXT_OPTIONS_CLIP);
    }
}
pub(super) unsafe fn fill(d:&Renderer,r:Rect,c:u32){if !valid(r){return}d.brush(c);d.target.FillRectangle(&bounds(r),&d.brush);}
pub(super) unsafe fn rounded(d:&Renderer,r:Rect,bg:u32,border:u32,radius:i32){
    if !valid(r){return}let radius=(radius as f32).min((r.right-r.left)as f32/2.).min((r.bottom-r.top)as f32/2.);
    let outer=D2D1_ROUNDED_RECT{rect:bounds(r),radiusX:radius,radiusY:radius};d.brush(if bg==border{bg}else{border});d.target.FillRoundedRectangle(&outer,&d.brush);
    if bg!=border && r.right-r.left>2 && r.bottom-r.top>2{
        let inner=D2D1_ROUNDED_RECT{rect:bounds(rect(r.left+1,r.top+1,r.right-1,r.bottom-1)),radiusX:(radius-1.).max(0.),radiusY:(radius-1.).max(0.)};d.brush(bg);d.target.FillRoundedRectangle(&inner,&d.brush);
    }
}
pub(super) unsafe fn island(d:&Renderer,r:Rect,border:u32){rounded(d,r,theme().island_background,border,12);}
pub(super) unsafe fn glow(d:&Renderer,r:Rect,c:u32,base:u32,radius:i32){
    // Subtle antialiased halo, no stack of hard GDI outlines.
    for i in (1..=4).rev(){let v=mix(base,c,0.035*(5-i)as f32);rounded(d,rect(r.left-i,r.top-i,r.right+i,r.bottom+i),v,v,radius+i);}
    rounded(d,r,c,c,radius);
}
pub(super) unsafe fn track(d:&Renderer,r:Rect,fraction:Option<f64>,c:u32){
    rounded(d,r,theme().island_border,theme().island_border,1);
    if let Some(v)=fraction {let n=(r.right-r.left) as f32*v.clamp(0.,1.) as f32;if n>0.{
        let end=r.left as f32+n;let rr=D2D1_ROUNDED_RECT{rect:D2D_RECT_F{left:r.left as f32,top:r.top as f32,right:end,bottom:r.bottom as f32},radiusX:1_f32.min(n/2.),radiusY:1.};d.brush(c);d.target.FillRoundedRectangle(&rr,&d.brush);
    }}
}
// Icon source coordinates follow the reference's 24x24 SVG viewBox. Draw at
// 20 physical pixels, with 1.5px antialiased strokes and rounded joins/caps.
pub(super) unsafe fn icon(d:&Renderer,r:Rect,kind:Icon,c:u32){
    icon_at_angle(d,r,kind,c,0.);
}
pub(super) unsafe fn direction(d:&Renderer,r:Rect,angle:f32,c:u32){
    icon_at_angle(d,r,Icon::DirectionHorizontal,c,angle);
}
unsafe fn icon_at_angle(d:&Renderer,r:Rect,kind:Icon,c:u32,angle:f32){
    let cx=(r.left+r.right)as f32/2.;let cy=(r.top+r.bottom)as f32/2.;let scale=20./24.;let sw=1.5;
    let (sin,cos)=angle.to_radians().sin_cos();
    let p=|a:f32,b:f32|{let a=a-12.;let b=b-12.;point(cx+(a*cos-b*sin)*scale,cy+(a*sin+b*cos)*scale)};d.brush(c);
    // Animated intermediate angles are intentionally not cached.
    let cacheable=angle==0. || angle==90.;
    let line=|pts:&[(f32,f32)]|{
        if pts.len()<2 || pts.len()>8{return}
        let mut points=[point(0.,0.);8];
        for (dst,&(a,b)) in points.iter_mut().zip(pts){*dst=p(a,b);}
        if let Ok(path)=d.path(&points[..pts.len()],false,cacheable){d.target.DrawGeometry(&path,&d.brush,sw,&d.stroke);}
    };
    let ellipse=|a:f32,b:f32,rx:f32,ry:f32,filled:bool|{let q=p(a,b);d.ellipse(q.x,q.y,rx*scale,ry*scale,sw,filled);};
    let curve=|start:(f32,f32),a:(f32,f32),b:(f32,f32),end:(f32,f32)|{
        let points=[p(start.0,start.1),p(a.0,a.1),p(b.0,b.1),p(end.0,end.1)];
        if let Ok(path)=d.path(&points,true,cacheable){d.target.DrawGeometry(&path,&d.brush,sw,&d.stroke);}
    };
    match kind{
        Icon::DirectionHorizontal=>{line(&[(3.,12.),(21.,12.)]);line(&[(10.,5.),(3.,12.),(10.,19.)]);line(&[(14.,5.),(21.,12.),(14.,19.)]);},
        Icon::DirectionVertical=>{line(&[(12.,3.),(12.,21.)]);line(&[(5.,10.),(12.,3.),(19.,10.)]);line(&[(5.,14.),(12.,21.),(19.,14.)]);},
        Icon::Check=>line(&[(4.,12.),(9.,17.),(20.,6.)]),
        Icon::Previous=>{line(&[(6.,5.),(6.,19.)]);line(&[(19.,6.),(19.,18.),(10.,12.),(19.,6.)]);},
        Icon::Next=>{line(&[(18.,5.),(18.,19.)]);line(&[(5.,6.),(5.,18.),(14.,12.),(5.,6.)]);},
        Icon::Play=>line(&[(8.,6.),(18.,12.),(8.,18.),(8.,6.)]),
        Icon::Pause=>{line(&[(9.,6.),(9.,18.)]);line(&[(15.,6.),(15.,18.)]);},
        Icon::Globe=>{ellipse(12.,12.,9.,9.,false);line(&[(3.,12.),(21.,12.)]);curve((12.,3.),(15.,6.),(15.,18.),(12.,21.));curve((12.,3.),(9.,6.),(9.,18.),(12.,21.));},
        Icon::Music=>{line(&[(9.,18.),(9.,6.),(19.,4.),(19.,16.)]);ellipse(7.,18.,2.5,2.5,false);ellipse(17.,16.,2.5,2.5,false);},
        Icon::Tray=>line(&[(6.,9.),(12.,15.),(18.,9.)]),
        Icon::Wifi=>{curve((2.,9.),(7.5,3.8),(16.5,3.8),(22.,9.));curve((5.,12.5),(9.,8.8),(15.,8.8),(19.,12.5));curve((8.5,16.),(10.5,14.),(13.5,14.),(15.5,16.));ellipse(12.,19.5,0.9,0.9,true);},
        Icon::Volume=>{line(&[(4.,9.),(4.,15.),(8.,15.),(13.,19.),(13.,5.),(8.,9.),(4.,9.)]);curve((16.5,9.),(19.,10.5),(19.,13.5),(16.5,15.));},
        _=>{for a in [5.,12.,19.]{ellipse(a,12.,1.1,1.1,true);}},
    }
}
