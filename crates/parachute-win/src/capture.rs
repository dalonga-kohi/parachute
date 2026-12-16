//! Continuous screen capture.
//!
//! Primary path: DXGI Desktop Duplication on a dedicated thread. Every new desktop image
//! is copied GPU-side into a private texture (practically free) and the change sequence
//! number is bumped only when DXGI reports dirty/move rects — pointer-only updates do not
//! count. The expensive GPU→CPU readback happens **lazily**, only when a consumer asks for
//! pixels (`latest` / `wait_change`), so an idle agent costs almost nothing even while a
//! video plays.
//!
//! Fallback: GDI `BitBlt` polling at ~30 fps with change detection, used when duplication
//! is unavailable (RDP sessions, some hybrid-GPU laptops, too many duplication clients).
//!
//! Rotated monitors: the duplicated image comes in scan-out orientation; readback rotates
//! it into desktop orientation (best effort, per the DXGI_MODE_ROTATION value).
//!
//! Windows with `WDA_EXCLUDEFROMCAPTURE` display affinity (our overlay) are excluded by
//! both paths.

use parachute_core::Result;
use parachute_core::platform::ScreenSource;
use parachute_core::types::{Frame, MonitorInfo, Point, Rect};
use parking_lot::{Condvar, Mutex};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{LPARAM, POINT, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_ROTATE90,
    DXGI_MODE_ROTATION_ROTATE180, DXGI_MODE_ROTATION_ROTATE270, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    DXGI_OUTDUPL_MOVE_RECT, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
    IDXGIResource,
};
use windows::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumDisplayMonitors, GdiFlush, GetDC, GetMonitorInfoW, HDC,
    HGDIOBJ, HMONITOR, MONITORINFO, MONITORINFOEXW, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, MONITORINFOF_PRIMARY};
use windows::core::{BOOL, Interface};

/// How long a consumer waits for the very first frame / a readback.
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_millis(1500);
/// AcquireNextFrame timeout; bounds readback latency when the screen is static.
const ACQUIRE_TIMEOUT_MS: u32 = 8;
const GDI_INTERVAL: Duration = Duration::from_millis(33);

// ---------------------------------------------------------------------------------------
// Monitor enumeration
// ---------------------------------------------------------------------------------------

#[derive(Clone)]
struct MonitorHandle {
    info: MonitorInfo,
    hmon: HMONITOR,
}
// HMONITOR is a plain handle value, valid process-wide.
unsafe impl Send for MonitorHandle {}
unsafe impl Sync for MonitorHandle {}

fn enumerate_monitors() -> Vec<MonitorHandle> {
    unsafe extern "system" fn cb(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let list = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
        list.push(h);
        BOOL(1)
    }
    let mut handles: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut handles as *mut _ as isize));
    }
    let mut out: Vec<MonitorHandle> = handles
        .into_iter()
        .filter_map(|h| unsafe {
            let mut mi = MONITORINFOEXW::default();
            mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if !GetMonitorInfoW(h, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
                return None;
            }
            let r = mi.monitorInfo.rcMonitor;
            let len = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(mi.szDevice.len());
            let name = String::from_utf16_lossy(&mi.szDevice[..len]);
            let (mut dx, mut dy) = (96u32, 96u32);
            let scale = if GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() {
                dx as f32 / 96.0
            } else {
                1.0
            };
            Some(MonitorHandle {
                info: MonitorInfo {
                    index: 0,
                    name,
                    rect: Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top),
                    primary: mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
                    scale,
                },
                hmon: h,
            })
        })
        .collect();
    // Primary first, then left-to-right, top-to-bottom: index 0 is always the primary display.
    out.sort_by_key(|m| (!m.info.primary, m.info.rect.x, m.info.rect.y));
    for (i, m) in out.iter_mut().enumerate() {
        m.info.index = i;
    }
    out
}

fn cursor_pos() -> Option<Point> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p).ok().map(|_| Point::new(p.x, p.y)) }
}

// ---------------------------------------------------------------------------------------
// Shared state between the capture thread and consumers
// ---------------------------------------------------------------------------------------

#[derive(Default)]
struct State {
    /// Latest change sequence number observed by the capture thread.
    seq: u64,
    /// Timestamp of the latest content change, independent of GPU readback.
    changed_at: Option<Instant>,
    /// Last frame read back to CPU memory.
    frame: Option<Arc<Frame>>,
    /// A consumer wants pixels for `seq`.
    readback_requested: bool,
    /// Fatal capture error (both paths failed).
    error: Option<String>,
}

struct Shared {
    state: Mutex<State>,
    cv: Condvar,
    stop: AtomicBool,
}

impl Shared {
    fn new() -> Arc<Self> {
        Arc::new(Self { state: Mutex::new(State::default()), cv: Condvar::new(), stop: AtomicBool::new(false) })
    }
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
    /// Mark that the screen changed.
    fn bump(&self) {
        let mut s = self.state.lock();
        s.seq += 1;
        s.changed_at = Some(Instant::now());
        self.cv.notify_all();
    }
    fn publish(&self, frame: Frame) {
        let mut s = self.state.lock();
        s.readback_requested = false;
        s.frame = Some(Arc::new(frame));
        self.cv.notify_all();
    }
    fn wants_readback(&self) -> bool {
        let s = self.state.lock();
        s.readback_requested && s.frame.as_ref().is_none_or(|f| f.seq < s.seq)
    }
    fn current_seq(&self) -> u64 {
        self.state.lock().seq
    }
    fn fail(&self, msg: String) {
        let mut s = self.state.lock();
        s.error = Some(msg);
        self.cv.notify_all();
    }
}

// ---------------------------------------------------------------------------------------
// Public type
// ---------------------------------------------------------------------------------------

struct Worker {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    fn start(mon: MonitorHandle) -> Self {
        let shared = Shared::new();
        let sh = shared.clone();
        let thread = std::thread::Builder::new()
            .name("parachute-capture".into())
            .spawn(move || capture_thread(sh, mon))
            .expect("spawn capture thread");
        Self { shared, thread: Some(thread) }
    }
    fn stop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.cv.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct DxgiScreen {
    monitors: Mutex<Vec<MonitorHandle>>,
    worker: Mutex<Worker>,
}

impl DxgiScreen {
    pub fn start(monitor: usize) -> Result<Self> {
        let monitors = enumerate_monitors();
        if monitors.is_empty() {
            anyhow::bail!("no display monitors found");
        }
        let idx = if monitor < monitors.len() { monitor } else { 0 };
        let worker = Worker::start(monitors[idx].clone());
        Ok(Self { monitors: Mutex::new(monitors), worker: Mutex::new(worker) })
    }

    fn shared(&self) -> Arc<Shared> {
        self.worker.lock().shared.clone()
    }

    /// Request (if needed) and wait for a CPU frame with seq >= `min_seq`.
    fn read_frame(shared: &Shared, min_seq: u64, timeout: Duration) -> Result<Arc<Frame>> {
        let deadline = Instant::now() + timeout;
        let mut s = shared.state.lock();
        // Fixed target so a constantly changing screen (video) can't make us chase forever.
        let target = min_seq.max(s.seq);
        loop {
            if let Some(f) = &s.frame {
                if f.seq >= target {
                    return Ok(f.clone());
                }
            }
            if let Some(e) = &s.error {
                if let Some(f) = &s.frame {
                    return Ok(f.clone());
                }
                anyhow::bail!("screen capture failed: {e}");
            }
            s.readback_requested = true;
            if shared.cv.wait_until(&mut s, deadline).timed_out() {
                return match &s.frame {
                    Some(f) => Ok(f.clone()),
                    None => Err(anyhow::anyhow!("timed out waiting for the first screen frame")),
                };
            }
        }
    }
}

impl ScreenSource for DxgiScreen {
    fn monitors(&self) -> Vec<MonitorInfo> {
        // Refresh on every call so hot-plugged displays show up.
        let fresh = enumerate_monitors();
        let mut m = self.monitors.lock();
        if !fresh.is_empty() {
            *m = fresh;
        }
        m.iter().map(|m| m.info.clone()).collect()
    }

    fn set_monitor(&self, index: usize) -> Result<()> {
        let monitors = enumerate_monitors();
        let Some(mon) = monitors.get(index).cloned() else {
            anyhow::bail!("monitor {index} does not exist ({} connected)", monitors.len());
        };
        *self.monitors.lock() = monitors;
        let mut w = self.worker.lock();
        w.stop();
        *w = Worker::start(mon);
        Ok(())
    }

    fn latest(&self) -> Result<Arc<Frame>> {
        let shared = self.shared();
        let seq = shared.current_seq();
        Self::read_frame(&shared, seq.max(1), FIRST_FRAME_TIMEOUT)
    }

    fn wait_change(&self, since_seq: u64, timeout: Duration) -> Result<Option<Arc<Frame>>> {
        let shared = self.shared();
        if Self::wait_seq_on(&shared, since_seq, timeout).is_none() {
            return Ok(None);
        }
        let seq = shared.current_seq();
        Self::read_frame(&shared, seq, FIRST_FRAME_TIMEOUT).map(Some)
    }

    fn current_seq(&self) -> Result<u64> {
        Ok(self.shared().current_seq())
    }

    fn stable_seq(&self, quiet: Duration) -> Option<u64> {
        let shared = self.shared();
        let state = shared.state.lock();
        (state.error.is_none() && state.changed_at?.elapsed() >= quiet).then_some(state.seq)
    }

    /// No readback: settling and `watch` only need to know *that* the screen changed.
    fn wait_seq(&self, since_seq: u64, timeout: Duration) -> Result<Option<u64>> {
        Ok(Self::wait_seq_on(&self.shared(), since_seq, timeout))
    }
}

impl DxgiScreen {
    fn wait_seq_on(shared: &Shared, since_seq: u64, timeout: Duration) -> Option<u64> {
        let deadline = Instant::now() + timeout;
        let mut s = shared.state.lock();
        while s.seq <= since_seq {
            if s.error.is_some() || shared.stopped() {
                return None;
            }
            if shared.cv.wait_until(&mut s, deadline).timed_out() {
                break;
            }
        }
        (s.seq > since_seq).then_some(s.seq)
    }
}

// ---------------------------------------------------------------------------------------
// Capture thread
// ---------------------------------------------------------------------------------------

fn capture_thread(shared: Arc<Shared>, mon: MonitorHandle) {
    let mut dxgi_failures = 0u32;
    let mut last_err = String::new();
    while !shared.stopped() {
        match Duplicator::new(&mon) {
            Ok(mut d) => {
                dxgi_failures = 0;
                match d.run(&shared, &mon) {
                    Ok(()) => return, // stopped
                    Err(e) => {
                        // ACCESS_LOST and friends: recreate after a short pause.
                        tracing::debug!("desktop duplication interrupted: {e}");
                        last_err = e.to_string();
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            }
            Err(e) => {
                dxgi_failures += 1;
                last_err = e.to_string();
                tracing::debug!("desktop duplication unavailable ({dxgi_failures}): {e}");
                if dxgi_failures >= 5 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100 * dxgi_failures as u64));
            }
        }
    }
    if shared.stopped() {
        return;
    }
    tracing::warn!("falling back to GDI capture: {last_err}");
    if let Err(e) = gdi_loop(&shared, &mon) {
        shared.fail(format!("{e} (duplication: {last_err})"));
    }
}

struct Duplicator {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    dupl: IDXGIOutputDuplication,
    rotation: DXGI_MODE_ROTATION,
    /// Private GPU copy of the latest desktop image.
    gpu_copy: Option<ID3D11Texture2D>,
    staging: Option<ID3D11Texture2D>,
    tex_w: u32,
    tex_h: u32,
    metadata: Vec<u8>,
}

impl Duplicator {
    fn new(mon: &MonitorHandle) -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let mut i = 0;
            loop {
                let adapter: IDXGIAdapter1 = factory.EnumAdapters1(i)?; // NOT_FOUND ends the search
                i += 1;
                let mut j = 0;
                while let Ok(output) = adapter.EnumOutputs(j) {
                    j += 1;
                    let desc = output.GetDesc()?;
                    if desc.Monitor != mon.hmon {
                        continue;
                    }
                    let mut device: Option<ID3D11Device> = None;
                    let mut ctx: Option<ID3D11DeviceContext> = None;
                    D3D11CreateDevice(
                        &adapter,
                        D3D_DRIVER_TYPE_UNKNOWN,
                        Default::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        None,
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        None,
                        Some(&mut ctx),
                    )?;
                    let device = device.ok_or_else(|| anyhow::anyhow!("no D3D11 device"))?;
                    let ctx = ctx.ok_or_else(|| anyhow::anyhow!("no D3D11 context"))?;
                    let output1: IDXGIOutput1 = output.cast()?;
                    let dupl = output1.DuplicateOutput(&device)?;
                    let dd = dupl.GetDesc();
                    return Ok(Self {
                        device,
                        ctx,
                        dupl,
                        rotation: dd.Rotation,
                        gpu_copy: None,
                        staging: None,
                        tex_w: 0,
                        tex_h: 0,
                        metadata: Vec::new(),
                    });
                }
            }
        }
    }

    fn ensure_textures(&mut self, w: u32, h: u32) -> Result<()> {
        if self.gpu_copy.is_some() && self.tex_w == w && self.tex_h == h {
            return Ok(());
        }
        let mut desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: 0,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut gpu = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut gpu))? };
        desc.Usage = D3D11_USAGE_STAGING;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut staging))? };
        self.gpu_copy = gpu;
        self.staging = staging;
        self.tex_w = w;
        self.tex_h = h;
        Ok(())
    }

    /// True if the frame carries real content changes (dirty or move rects).
    fn has_content_change(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO) -> bool {
        if info.LastPresentTime == 0 || info.AccumulatedFrames == 0 {
            return false; // pointer-only update
        }
        let size = info.TotalMetadataBufferSize as usize;
        if size == 0 {
            return false;
        }
        if self.metadata.len() < size {
            self.metadata.resize(size, 0);
        }
        unsafe {
            let mut required = 0u32;
            if self
                .dupl
                .GetFrameMoveRects(
                    size as u32,
                    self.metadata.as_mut_ptr() as *mut DXGI_OUTDUPL_MOVE_RECT,
                    &mut required,
                )
                .is_ok()
                && required > 0
            {
                return true;
            }
            let mut required = 0u32;
            match self.dupl.GetFrameDirtyRects(size as u32, self.metadata.as_mut_ptr() as *mut RECT, &mut required) {
                Ok(()) => required > 0,
                Err(_) => true, // be conservative
            }
        }
    }

    /// Main loop; returns Ok(()) when stopped, Err on ACCESS_LOST or device errors.
    fn run(&mut self, shared: &Shared, mon: &MonitorHandle) -> Result<()> {
        let mut have_image = false;
        while !shared.stopped() {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            let acquired = unsafe { self.dupl.AcquireNextFrame(ACQUIRE_TIMEOUT_MS, &mut info, &mut res) };
            match acquired {
                Ok(()) => {
                    let first = !have_image;
                    let changed = first || self.has_content_change(&info);
                    if changed {
                        if let Some(res) = res.as_ref() {
                            let tex: ID3D11Texture2D = res.cast()?;
                            let mut d = D3D11_TEXTURE2D_DESC::default();
                            unsafe { tex.GetDesc(&mut d) };
                            self.ensure_textures(d.Width, d.Height)?;
                            unsafe { self.ctx.CopyResource(self.gpu_copy.as_ref().unwrap(), &tex) };
                            have_image = true;
                            shared.bump();
                        }
                    }
                    drop(res);
                    unsafe {
                        let _ = self.dupl.ReleaseFrame();
                    }
                }
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {}
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => return Err(e.into()),
                Err(e) => return Err(e.into()),
            }
            if have_image && shared.wants_readback() {
                let seq = shared.current_seq();
                let frame = self.readback(mon, seq)?;
                shared.publish(frame);
            }
        }
        Ok(())
    }

    fn readback(&mut self, mon: &MonitorHandle, seq: u64) -> Result<Frame> {
        let gpu = self.gpu_copy.as_ref().unwrap();
        let staging = self.staging.as_ref().unwrap();
        unsafe { self.ctx.CopyResource(staging, gpu) };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe { self.ctx.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))? };
        let (sw, sh) = (self.tex_w as usize, self.tex_h as usize);
        let pitch = mapped.RowPitch as usize;
        let src = unsafe { std::slice::from_raw_parts(mapped.pData as *const u8, pitch * sh) };
        let (w, h, buf) = rotate_copy(src, sw, sh, pitch, self.rotation);
        unsafe { self.ctx.Unmap(staging, 0) };
        Ok(Frame {
            width: w as u32,
            height: h as u32,
            stride: (w * 4) as u32,
            bgra: Arc::new(buf),
            origin: Point::new(mon.info.rect.x, mon.info.rect.y),
            seq,
            captured_at: Instant::now(),
            cursor: cursor_pos(),
        })
    }
}

/// Copy a pitched BGRA image into a tightly packed buffer in desktop orientation.
fn rotate_copy(src: &[u8], sw: usize, sh: usize, pitch: usize, rot: DXGI_MODE_ROTATION) -> (usize, usize, Vec<u8>) {
    let px = |x: usize, y: usize| -> [u8; 4] {
        let o = y * pitch + x * 4;
        [src[o], src[o + 1], src[o + 2], 255]
    };
    if rot == DXGI_MODE_ROTATION_ROTATE90 || rot == DXGI_MODE_ROTATION_ROTATE270 {
        let (w, h) = (sh, sw);
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let p = if rot == DXGI_MODE_ROTATION_ROTATE90 { px(y, sh - 1 - x) } else { px(sw - 1 - y, x) };
                out[(y * w + x) * 4..][..4].copy_from_slice(&p);
            }
        }
        (w, h, out)
    } else if rot == DXGI_MODE_ROTATION_ROTATE180 {
        let mut out = vec![0u8; sw * sh * 4];
        for y in 0..sh {
            for x in 0..sw {
                out[(y * sw + x) * 4..][..4].copy_from_slice(&px(sw - 1 - x, sh - 1 - y));
            }
        }
        (sw, sh, out)
    } else {
        let row = sw * 4;
        // One copy, no zero-fill first (that would be a second full pass over up to 33 MB).
        let out = if pitch == row {
            src[..row * sh].to_vec()
        } else {
            let mut out = Vec::with_capacity(row * sh);
            for y in 0..sh {
                out.extend_from_slice(&src[y * pitch..y * pitch + row]);
            }
            out
        };
        (sw, sh, out)
    }
}

// ---------------------------------------------------------------------------------------
// GDI fallback
// ---------------------------------------------------------------------------------------

fn gdi_loop(shared: &Shared, mon: &MonitorHandle) -> Result<()> {
    let r = mon.info.rect;
    let (w, h) = (r.w.max(1), r.h.max(1));
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            anyhow::bail!("GetDC failed");
        }
        let mem = CreateCompatibleDC(Some(screen));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let dib = match CreateDIBSection(Some(mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(b) => b,
            Err(e) => {
                let _ = DeleteDC(mem);
                ReleaseDC(None, screen);
                return Err(e.into());
            }
        };
        let old = SelectObject(mem, HGDIOBJ(dib.0));
        let len = (w * h * 4) as usize;
        let mut prev: Option<Arc<Vec<u8>>> = None;
        let mut result = Ok(());
        while !shared.stopped() {
            let t0 = Instant::now();
            if let Err(e) = BitBlt(mem, 0, 0, w, h, Some(screen), r.x, r.y, SRCCOPY | CAPTUREBLT) {
                result = Err(e.into());
                break;
            }
            // Finish pending DIB writes before reading. BI_RGB reserves the fourth
            // byte and may return zero there even when the visible pixels match.
            if let Err(e) = GdiFlush().ok() {
                result = Err(e.into());
                break;
            }
            let cur = std::slice::from_raw_parts_mut(bits as *mut u8, len);
            for alpha in cur.iter_mut().skip(3).step_by(4) {
                *alpha = 255;
            }
            let changed = prev.as_ref().is_none_or(|p| p.as_slice() != cur);
            if changed {
                let buf = Arc::new(cur.to_vec());
                prev = Some(buf.clone());
                // GDI path always has pixels in hand: bump and publish together.
                let seq = {
                    let mut s = shared.state.lock();
                    s.seq += 1;
                    s.changed_at = Some(Instant::now());
                    s.seq
                };
                shared.publish(Frame {
                    width: w as u32,
                    height: h as u32,
                    stride: (w * 4) as u32,
                    bgra: buf,
                    origin: Point::new(r.x, r.y),
                    seq,
                    captured_at: Instant::now(),
                    cursor: cursor_pos(),
                });
            } else if shared.wants_readback() {
                // Consumer waiting on an already-published seq: re-notify.
                let mut s = shared.state.lock();
                s.readback_requested = false;
                shared.cv.notify_all();
            }
            let spent = t0.elapsed();
            if spent < GDI_INTERVAL {
                std::thread::sleep(GDI_INTERVAL - spent);
            }
        }
        SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(dib.0));
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        result
    }
}
