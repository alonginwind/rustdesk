// Unprivileged half of the split DRM/KMS capture path: the root `--service` exports a scanout
// dma-buf fd + descriptor, this side imports it and EGL-detiles. libEGL/libGLESv2 are dlopen'd
// in the UNPRIVILEGED process on this path; the root service loads them only if it falls back to
// its own CPU-mapped grab (`drmtap_grab_mapped`).

use super::drmtap_dl::{
    self, drmtap_ctx, drmtap_dmabuf_desc, drmtap_frame_info, drmtap_nv12_frame, DrmtapLib,
};
use super::Pixfmt;
use hbb_common::log;
use std::ffi::CString;
use std::io;
use std::os::fd::RawFd;
use std::os::raw::c_int;

use super::drm_reader::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888,
    MAX_DIM, MAX_FRAME_BYTES,
};

const DRM_FORMAT_NV12: u32 = 0x3231_564e; // 'NV12'

/// An NV12 dma-buf frame converted on the GPU into a VAAPI surface. The surface stays alive until
/// dropped; `release` is safe from any thread and after the converter was closed, so the frame can
/// travel to another thread (e.g. an encoder queue).
pub struct DmabufFrame {
    raw: drmtap_nv12_frame,
    release: unsafe extern "C" fn(*mut drmtap_nv12_frame),
}

// SAFETY: the frame is a plain descriptor; `release` is documented thread-safe by libdrmtap.
unsafe impl Send for DmabufFrame {}

impl DmabufFrame {
    pub fn fd(&self) -> RawFd {
        self.raw.dma_buf_fd
    }

    pub fn width(&self) -> u32 {
        self.raw.width
    }

    pub fn height(&self) -> u32 {
        self.raw.height
    }

    pub fn format(&self) -> u32 {
        self.raw.format
    }

    pub fn modifier(&self) -> u64 {
        self.raw.modifier
    }

    pub fn num_planes(&self) -> u32 {
        self.raw.num_planes
    }

    pub fn offsets(&self) -> [u32; 2] {
        self.raw.offsets
    }

    pub fn pitches(&self) -> [u32; 2] {
        self.raw.pitches
    }
}

impl Drop for DmabufFrame {
    fn drop(&mut self) {
        if self.raw.dma_buf_fd >= 0 || !self.raw._priv.is_null() {
            // SAFETY: `release` came from the libdrmtap that produced `raw` and is thread-safe.
            unsafe { (self.release)(&mut self.raw) };
            self.raw.dma_buf_fd = -1;
            self.raw._priv = std::ptr::null_mut();
        }
    }
}

fn errno_to_io(what: &str, ret: c_int) -> io::Error {
    let errno = -ret;
    if errno == hbb_common::libc::EAGAIN
        || errno == hbb_common::libc::EBUSY
        || errno == hbb_common::libc::EINTR
    {
        return io::ErrorKind::WouldBlock.into();
    }
    io::Error::new(io::ErrorKind::Other, format!("{what} failed: errno {errno}"))
}

fn validate_desc(desc: &mut drmtap_dmabuf_desc) -> io::Result<()> {
    let (w, h) = (desc.width, desc.height);
    if w == 0 || h == 0 || w > MAX_DIM || h > MAX_DIM {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("drm: refusing a dma-buf descriptor with geometry {w}x{h}"),
        ));
    }
    // Reject, do not clamp, and write the normalized count back so the C reads the count bounded here.
    let planes = if desc.num_planes == 0 { 1 } else { desc.num_planes };
    if planes > 4 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "drm: refusing a dma-buf descriptor with num_planes {} (1..=4)",
                desc.num_planes
            ),
        ));
    }
    desc.num_planes = planes;
    let planes = planes as usize;
    for p in 0..planes {
        let extent = (desc.pitches[p] as usize)
            .checked_mul(h as usize)
            .and_then(|rows| rows.checked_add(desc.offsets[p] as usize));
        match extent {
            Some(end) if end <= MAX_FRAME_BYTES => {}
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "drm: refusing dma-buf plane {p} (offset {} pitch {} over {h} rows -> {other:?}, cap {MAX_FRAME_BYTES})",
                        desc.offsets[p], desc.pitches[p]
                    ),
                ));
            }
        }
    }
    Ok(())
}

fn validate_nv12_frame(raw: &drmtap_nv12_frame) -> io::Result<()> {
    let (w, h) = (raw.width, raw.height);
    if raw.dma_buf_fd < 0 || w == 0 || h == 0 || w > MAX_DIM || h > MAX_DIM {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!(
                "drmtap NV12 convert produced an invalid frame (fd {} {w}x{h})",
                raw.dma_buf_fd
            ),
        ));
    }
    let uv_pitch_min = (w + 1) & !1;
    if raw.format != DRM_FORMAT_NV12
        || raw.num_planes != 2
        || raw.pitches[0] < w
        || raw.pitches[1] < uv_pitch_min
    {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!(
                "drmtap NV12 convert produced an unsupported layout (fourcc {:#010x}, planes {}, pitches {:?}, {w}x{h})",
                raw.format, raw.num_planes, raw.pitches
            ),
        ));
    }
    Ok(())
}

/// Unprivileged DRM render-node convert context. !Send/!Sync via the raw ctx pointer: the context
/// and libdrmtap's thread-local EGL state must be created, used (`convert`) and closed on ONE thread.
pub struct RenderConverter {
    lib: &'static DrmtapLib,
    ctx: *mut drmtap_ctx,
}

impl RenderConverter {
    /// `node` is the render node of the GPU that exports the scanout; `None`/invalid path falls back to libdrmtap auto-selection.
    pub fn open_render(node: Option<&str>) -> Option<RenderConverter> {
        let lib = drmtap_dl::get()?;
        let open_render = lib.open_render;
        let node_cstr = match node.filter(|n| !n.is_empty()) {
            None => None,
            // Open the CANONICAL path the gate resolved: opening the IPC string would re-walk its symlinks after the check.
            Some(n) => match super::drm_reader::device_under_dev_dri(n) {
                None => {
                    log::warn!("drm: render node {n:?} is not under /dev/dri; auto-selecting");
                    None
                }
                Some(canonical) => canonical.to_str().and_then(|s| CString::new(s).ok()),
            },
        };
        // SAFETY: resolved C entry point; `node_cstr` outlives the call, NULL requests auto-selection.
        let ctx = unsafe {
            open_render(node_cstr.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()))
        };
        if ctx.is_null() {
            log::info!(
                "drmtap_open_render({}) failed; no usable DRM render node",
                node_cstr.as_ref().map_or("NULL".to_owned(), |c| format!("{c:?}"))
            );
            return None;
        }
        match node_cstr {
            Some(c) => log::info!(
                "drm: opened unprivileged convert context on the exporting GPU ({c:?})"
            ),
            None => log::info!(
                "drm: opened unprivileged render-node convert context (auto-selected)"
            ),
        }
        Some(RenderConverter { lib, ctx })
    }

    /// Returns context-owned linear pixels valid ONLY until the next `convert()`; row stride is `len / height`.
    pub fn convert(
        &mut self,
        desc: &mut drmtap_dmabuf_desc,
        received_fd: RawFd,
    ) -> io::Result<(&[u8], u32, u32, Pixfmt)> {
        validate_desc(desc)?;
        let convert_dmabuf = self.lib.convert_dmabuf;
        // LOAD-BEARING: the fd the exporter serialized was process-local; -1 means reuse the cached import for `fb_id`.
        desc.dma_buf_fd = received_fd;
        // SAFETY: self.ctx is a valid render context; `desc` is fully initialized; `frame` is zeroed
        // before the call. libdrmtap OWNS `frame.data`: no release/free from this side (drmtap.h).
        unsafe {
            let mut frame: drmtap_frame_info = std::mem::zeroed();
            let ret = convert_dmabuf(self.ctx, &*desc as *const drmtap_dmabuf_desc, &mut frame);
            if ret < 0 {
                let errno = -ret;
                if errno == hbb_common::libc::EAGAIN
                    || errno == hbb_common::libc::EBUSY
                    || errno == hbb_common::libc::EINTR
                {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    format!("drmtap_convert_dmabuf failed: errno {errno}"),
                ));
            }
            if frame.data.is_null() || frame.width == 0 || frame.height == 0 || frame.stride == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    "drmtap_convert_dmabuf produced an empty frame",
                ));
            }
            let w = frame.width;
            let h = frame.height;
            let stride = frame.stride as usize;
            // A stride below 32bpp under-sizes the row and, read as BGRA downstream, discloses adjacent memory.
            if w > MAX_DIM || h > MAX_DIM || stride < (w as usize) * 4 {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    format!(
                        "drmtap_convert_dmabuf bad geometry {w}x{h} stride {stride} fourcc {:#010x}",
                        frame.format
                    ),
                ));
            }
            let len = match stride.checked_mul(h as usize) {
                Some(sz) if sz > 0 && sz <= MAX_FRAME_BYTES => sz,
                other => {
                    return Err(io::Error::new(
                        io::ErrorKind::Other,
                        format!("drmtap_convert_dmabuf frame size out of range ({other:?} bytes)"),
                    ));
                }
            };
            let pixfmt = match frame.format {
                DRM_FORMAT_XRGB8888 | DRM_FORMAT_ARGB8888 => Pixfmt::BGRA,
                DRM_FORMAT_XBGR8888 | DRM_FORMAT_ABGR8888 => Pixfmt::RGBA,
                // Unset by an older convert -> libdrmtap's normalized BGRA.
                0 => Pixfmt::BGRA,
                other => {
                    return Err(io::Error::new(
                        io::ErrorKind::Other,
                        format!("drmtap_convert_dmabuf produced an unsupported output fourcc {other:#010x}"),
                    ));
                }
            };
            let data = std::slice::from_raw_parts(frame.data as *const u8, len);
            Ok((data, w, h, pixfmt))
        }
    }

    /// Composes a packet from `DrmReader::grab_packet` into one CRTC-sized frame; libdrmtap checks
    /// the bytes and every fd before it uses them. Same output contract and checks as `convert()`.
    pub fn convert_packet(
        &mut self,
        bytes: &[u8],
        fds: &[RawFd],
    ) -> io::Result<(&[u8], u32, u32, Pixfmt)> {
        let Some((_, _, convert_packet)) = self.lib.packet else {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "drm: libdrmtap has no packet API",
            ));
        };
        // SAFETY: self.ctx is a valid render context; `bytes` and `fds` are only read during the
        // call; `frame` is zeroed and libdrmtap owns its pixels, as in `convert()`.
        unsafe {
            let mut frame: drmtap_frame_info = std::mem::zeroed();
            let ret = convert_packet(
                self.ctx,
                bytes.as_ptr(),
                bytes.len(),
                fds.as_ptr(),
                fds.len(),
                &mut frame,
            );
            if ret < 0 {
                let errno = -ret;
                if errno == hbb_common::libc::EAGAIN
                    || errno == hbb_common::libc::EBUSY
                    || errno == hbb_common::libc::EINTR
                {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    format!("drmtap_convert_packet failed: errno {errno}"),
                ));
            }
            if frame.data.is_null() || frame.width == 0 || frame.height == 0 || frame.stride == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    "drmtap_convert_packet produced an empty frame",
                ));
            }
            let w = frame.width;
            let h = frame.height;
            let stride = frame.stride as usize;
            if w > MAX_DIM || h > MAX_DIM || stride < (w as usize) * 4 {
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    format!(
                        "drmtap_convert_packet bad geometry {w}x{h} stride {stride} fourcc {:#010x}",
                        frame.format
                    ),
                ));
            }
            let len = match stride.checked_mul(h as usize) {
                Some(sz) if sz > 0 && sz <= MAX_FRAME_BYTES => sz,
                other => {
                    return Err(io::Error::new(
                        io::ErrorKind::Other,
                        format!("drmtap_convert_packet frame size out of range ({other:?} bytes)"),
                    ));
                }
            };
            let pixfmt = match frame.format {
                DRM_FORMAT_XRGB8888 | DRM_FORMAT_ARGB8888 => Pixfmt::BGRA,
                DRM_FORMAT_XBGR8888 | DRM_FORMAT_ABGR8888 => Pixfmt::RGBA,
                other => {
                    return Err(io::Error::new(
                        io::ErrorKind::Other,
                        format!("drmtap_convert_packet produced an unsupported output fourcc {other:#010x}"),
                    ));
                }
            };
            let data = std::slice::from_raw_parts(frame.data as *const u8, len);
            Ok((data, w, h, pixfmt))
        }
    }

    /// The DRM `rotation` of the frame the last `convert_packet` produced: rotate-0 for a composed
    /// frame, the plane's own for one layer converted as its buffer. Same answers as
    /// `DrmReader::plane_rotation`.
    pub fn plane_rotation(&mut self) -> Option<u32> {
        let f = self.lib.plane_rotation?;
        let mut rotation: u32 = 0;
        // SAFETY: self.ctx is a live context and `rotation` outlives the call.
        let rc = unsafe { f(self.ctx, &mut rotation) };
        super::drm_reader::plane_rotation_answer(rc, rotation)
    }

    /// Whether the loaded libdrmtap carries the NV12 dma-buf output entry points.
    pub fn has_dmabuf_output(&self) -> bool {
        self.lib.nv12.is_some()
    }

    /// Turns the context's convert entry points into NV12 dma-buf producers. Must be called before
    /// the first NV12 convert so the EGL context is created with OpenGL ES 3.
    pub fn set_dmabuf_output(&mut self, enable: bool) -> io::Result<()> {
        let nv12 = self.lib.nv12.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "drm: libdrmtap has no NV12 dma-buf output",
            )
        })?;
        // SAFETY: self.ctx is a live render context; the flag is a plain c_int.
        let ret = unsafe { (nv12.enable_output)(self.ctx, enable as c_int) };
        if ret < 0 {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                format!(
                    "drmtap_enable_nv12_output({enable}) failed: errno {}",
                    -ret
                ),
            ));
        }
        Ok(())
    }

    /// Converts a scanout descriptor into an NV12 dma-buf instead of CPU pixels. Same input checks
    /// as `convert()`; `-EAGAIN` (all pooled surfaces held) maps to `WouldBlock`.
    pub fn convert_dmabuf_nv12(
        &mut self,
        desc: &mut drmtap_dmabuf_desc,
        received_fd: RawFd,
    ) -> io::Result<DmabufFrame> {
        let nv12 = self.lib.nv12.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "drm: libdrmtap has no NV12 dma-buf output",
            )
        })?;
        let (convert, release) = (nv12.convert_dmabuf, nv12.release);
        validate_desc(desc)?;
        // LOAD-BEARING: same fd handover as in `convert()`.
        desc.dma_buf_fd = received_fd;
        let mut raw = drmtap_nv12_frame::default();
        // SAFETY: self.ctx is a live render context; `desc` is validated and `raw` outlives the call.
        let ret = unsafe { convert(self.ctx, &*desc as *const drmtap_dmabuf_desc, &mut raw) };
        if ret < 0 {
            return Err(errno_to_io("drmtap_convert_dmabuf_nv12", ret));
        }
        let frame = DmabufFrame { raw, release };
        validate_nv12_frame(&frame.raw)?;
        Ok(frame)
    }

    /// Packet counterpart of `convert_dmabuf_nv12()`; same checks as `convert_packet()`.
    pub fn convert_packet_nv12(
        &mut self,
        bytes: &[u8],
        fds: &[RawFd],
    ) -> io::Result<DmabufFrame> {
        let (convert, release) = match self.lib.nv12.as_ref() {
            Some(nv12) => (nv12.convert_packet, nv12.release),
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "drm: libdrmtap has no NV12 dma-buf output",
                ))
            }
        };
        if self.lib.packet.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "drm: libdrmtap has no packet API",
            ));
        }
        let mut raw = drmtap_nv12_frame::default();
        // SAFETY: self.ctx is a live render context; `bytes`/`fds` are only read during the call.
        let ret = unsafe {
            convert(
                self.ctx,
                bytes.as_ptr(),
                bytes.len(),
                fds.as_ptr(),
                fds.len(),
                &mut raw,
            )
        };
        if ret < 0 {
            return Err(errno_to_io("drmtap_convert_packet_nv12", ret));
        }
        let frame = DmabufFrame { raw, release };
        validate_nv12_frame(&frame.raw)?;
        Ok(frame)
    }
}

impl Drop for RenderConverter {
    fn drop(&mut self) {
        if !self.ctx.is_null() {
            // SAFETY: ctx came from drmtap_open_render and is non-null; the !Send ctx pointer keeps
            // this drop on the thread that created and used it (thread-local EGL + cached imports).
            unsafe { (self.lib.close)(self.ctx) };
            self.ctx = std::ptr::null_mut();
        }
    }
}
