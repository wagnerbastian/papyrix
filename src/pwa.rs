//! Installable web app (PWA): manifest, service worker and app icons drawn at start-up.

use std::sync::OnceLock;

pub const MANIFEST: &str = r##"{
  "name": "Papyrix – Dokumentenarchiv",
  "short_name": "Papyrix",
  "description": "Das Dokumentenarchiv der Familie: hochladen, finden, sortieren.",
  "lang": "de",
  "start_url": "/",
  "scope": "/",
  "id": "/",
  "display": "standalone",
  "orientation": "any",
  "background_color": "#f4f7f6",
  "theme_color": "#0f9f78",
  "icons": [
    {"src": "/icon-192.png", "sizes": "192x192", "type": "image/png", "purpose": "any"},
    {"src": "/icon-512.png", "sizes": "512x512", "type": "image/png", "purpose": "any"},
    {"src": "/icon-maskable-512.png", "sizes": "512x512", "type": "image/png", "purpose": "maskable"}
  ],
  "shortcuts": [
    {"name": "Dokumente", "url": "/#docs", "icons": [{"src": "/icon-192.png", "sizes": "192x192"}]},
    {"name": "Assistent", "url": "/#chat", "icons": [{"src": "/icon-192.png", "sizes": "192x192"}]}
  ],
  "share_target": {
    "action": "/share-target",
    "method": "POST",
    "enctype": "multipart/form-data",
    "params": {
      "title": "title",
      "text": "text",
      "files": [{"name": "files", "accept": ["application/pdf", "image/*", "text/plain", ".pdf", ".jpg", ".jpeg", ".png", ".webp", ".tif", ".tiff", ".txt", ".md", ".zip", "application/zip"]}]
    }
  }
}"##;

/// Keeps the app shell for starting without network; API calls always go to the server.
/// Files shared from other apps ("Teilen → Papyrix") are parked here until the page uploads them.
pub const SERVICE_WORKER: &str = r##"const SHELL='ablage-shell-v1', SHARE='ablage-share';
self.addEventListener('install',e=>{e.waitUntil(caches.open(SHELL).then(c=>c.addAll(['/','/manifest.webmanifest','/icon-192.png'])).catch(()=>{}));self.skipWaiting()});
self.addEventListener('activate',e=>{e.waitUntil(caches.keys().then(ks=>Promise.all(ks.filter(k=>k!==SHELL&&k!==SHARE).map(k=>caches.delete(k)))).then(()=>self.clients.claim()))});
self.addEventListener('fetch',e=>{
  const req=e.request,u=new URL(req.url);
  if(u.origin!==location.origin)return;
  if(req.method==='POST'&&u.pathname==='/share-target'){
    e.respondWith((async()=>{
      try{const f=await req.formData();const c=await caches.open(SHARE);let i=Date.now();
        for(const file of f.getAll('files')){if(!file||!file.name)continue;
          await c.put('/shared/'+(i++)+'?name='+encodeURIComponent(file.name),new Response(file,{headers:{'Content-Type':file.type||'application/octet-stream'}}))}
      }catch(err){}
      return Response.redirect('/#share',303)})());
    return}
  if(req.method!=='GET'||u.pathname.startsWith('/api/')||u.pathname==='/mcp')return;
  if(req.mode==='navigate'||u.pathname==='/'||u.pathname==='/index.html'){
    e.respondWith(fetch(req).then(r=>{if(r.ok){const cp=r.clone();caches.open(SHELL).then(c=>c.put('/',cp))}return r}).catch(()=>caches.match('/')));
    return}
  e.respondWith(caches.match(req).then(r=>r||fetch(req)));
});
"##;

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

fn in_round_rect(x: f32, y: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> bool {
    if x < x0 || x > x1 || y < y0 || y > y1 {
        return false;
    }
    let cx = x.clamp(x0 + r, x1 - r);
    let cy = y.clamp(y0 + r, y1 - r);
    (x - cx).powi(2) + (y - cy).powi(2) <= r * r
}

/// Colour of one point of the icon (coordinates 0..1), None = transparent.
fn sample(x: f32, y: f32, maskable: bool) -> Option<[f32; 3]> {
    let g0 = [25.0, 192.0, 143.0];
    let g1 = [11.0, 143.0, 107.0];
    let white = [255.0, 255.0, 255.0];
    let fold = [207.0, 238.0, 227.0];
    let line = [15.0, 159.0, 120.0];
    let line_soft = [159.0, 216.0, 194.0];
    if !maskable && !in_round_rect(x, y, 0.0, 0.0, 1.0, 1.0, 0.225) {
        return None;
    }
    // maskable icons must keep the motif inside the inner 80 % circle
    let (s, o) = if maskable { (0.78, 0.11) } else { (1.0, 0.0) };
    let (px, py) = ((x - o) / s, (y - o) / s);
    let bg = mix(g0, g1, ((x + y) / 2.0).clamp(0.0, 1.0));
    // document sheet with a folded corner
    let (x0, y0, x1, y1, c) = (0.29, 0.2, 0.71, 0.8, 0.13);
    if in_round_rect(px, py, x0, y0, x1, y1, 0.045) {
        let fx = px - (x1 - c);
        let fy = py - y0;
        if fx > 0.0 && fy < c {
            return Some(if fx > fy { bg } else { fold });
        }
        for (i, ly) in [0.47f32, 0.57, 0.67].iter().enumerate() {
            let end = if i == 2 { 0.56 } else { 0.63 };
            if in_round_rect(px, py, 0.37, ly - 0.02, end, ly + 0.02, 0.02) {
                return Some(if i == 0 { line } else { line_soft });
            }
        }
        if in_round_rect(px, py, 0.37, 0.3, 0.5, 0.36, 0.02) {
            return Some(line);
        }
        return Some(white);
    }
    Some(bg)
}

fn draw(size: u32, maskable: bool) -> Vec<u8> {
    let mut img = image::RgbaImage::new(size, size);
    let n = 4; // 4×4 samples per pixel for smooth edges
    for py in 0..size {
        for px in 0..size {
            let (mut r, mut g, mut b, mut a) = (0.0, 0.0, 0.0, 0.0);
            for sy in 0..n {
                for sx in 0..n {
                    let x = (px as f32 + (sx as f32 + 0.5) / n as f32) / size as f32;
                    let y = (py as f32 + (sy as f32 + 0.5) / n as f32) / size as f32;
                    if let Some(c) = sample(x, y, maskable) {
                        r += c[0];
                        g += c[1];
                        b += c[2];
                        a += 1.0;
                    }
                }
            }
            let k = (n * n) as f32;
            if a > 0.0 {
                img.put_pixel(px, py, image::Rgba([(r / a) as u8, (g / a) as u8, (b / a) as u8, (a / k * 255.0) as u8]));
            }
        }
    }
    let mut out = std::io::Cursor::new(Vec::new());
    let _ = image::DynamicImage::ImageRgba8(img).write_to(&mut out, image::ImageFormat::Png);
    out.into_inner()
}

/// PNG bytes for the requested icon file name.
pub fn icon(name: &str) -> Option<Vec<u8>> {
    static I192: OnceLock<Vec<u8>> = OnceLock::new();
    static I512: OnceLock<Vec<u8>> = OnceLock::new();
    static MASK: OnceLock<Vec<u8>> = OnceLock::new();
    static APPLE: OnceLock<Vec<u8>> = OnceLock::new();
    Some(match name {
        "icon-192.png" | "favicon.png" => I192.get_or_init(|| draw(192, false)).clone(),
        "icon-512.png" => I512.get_or_init(|| draw(512, false)).clone(),
        "icon-maskable-512.png" => MASK.get_or_init(|| draw(512, true)).clone(),
        // iOS rounds the corners itself and wants no transparency
        "apple-touch-icon.png" => APPLE.get_or_init(|| draw(180, true)).clone(),
        _ => return None,
    })
}
