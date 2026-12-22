//! Immutable FFmpeg planes. Only screenshot/recording callers request packed copies.
use super::*;
use std::{
    ops::Deref,
    sync::{Mutex, OnceLock},
};

struct Frame(*mut ff::AVFrame);
// SAFETY: unique ownership; frame buffers are refcounted by FFmpeg.
unsafe impl Send for Frame {}
impl Frame {
    fn new() -> Result<Self> {
        let frame = Self(unsafe { ff::av_frame_alloc() });
        ensure!(!frame.0.is_null(), "av_frame_alloc failed");
        Ok(frame)
    }
}
impl Drop for Frame {
    fn drop(&mut self) {
        unsafe { ff::av_frame_free(&mut self.0) };
    }
}

/// Bounded pool of download destinations; keep allocations until all readers finish.
#[derive(Default)]
pub(super) struct DownloadPool(Mutex<Vec<Frame>>);

pub(super) struct CpuFrame {
    frame: Option<Frame>,
    pool: Option<Arc<DownloadPool>>,
}
// SAFETY: after construction no caller mutates the frame or its buffers. The
// last Arc returns it to the pool, so download never races an upload/readback.
unsafe impl Sync for CpuFrame {}
impl CpuFrame {
    pub(super) unsafe fn retain(src: *mut ff::AVFrame) -> Result<Arc<Self>> {
        let frame = Frame(unsafe { ff::av_frame_clone(src) });
        ensure!(!frame.0.is_null(), "av_frame_clone failed");
        Ok(Arc::new(Self {
            frame: Some(frame),
            pool: None,
        }))
    }
    pub(super) unsafe fn download(
        src: *mut ff::AVFrame,
        pool: &Arc<DownloadPool>,
    ) -> Result<Arc<Self>> {
        let free = pool.0.lock().unwrap().pop();
        let frame = free.map_or_else(Frame::new, Ok)?;
        let out = Self {
            frame: Some(frame),
            pool: Some(pool.clone()),
        };
        unsafe {
            let dst = out.ptr();
            // A resolution change invalidates an existing destination allocation.
            if (*dst).width != (*src).width || (*dst).height != (*src).height {
                ff::av_frame_unref(dst);
            }
            let r = ff::av_hwframe_transfer_data(dst, src, 0);
            ensure!(r >= 0, "av_hwframe_transfer_data = {r}");
        }
        Ok(Arc::new(out))
    }
    pub(super) fn ptr(&self) -> *mut ff::AVFrame {
        self.frame.as_ref().unwrap().0
    }
}
impl Drop for CpuFrame {
    fn drop(&mut self) {
        if let Some(pool) = &self.pool {
            let mut free = pool.0.lock().unwrap();
            if free.len() < 4 {
                free.push(self.frame.take().unwrap());
            }
        }
    }
}

#[derive(Default)]
pub(super) struct ChromaPool {
    raw: *mut ff::AVBufferPool,
    size: usize,
}
impl ChromaPool {
    fn get(&mut self, size: usize) -> Result<Buffer> {
        unsafe {
            if self.size != size || self.raw.is_null() {
                ff::av_buffer_pool_uninit(&mut self.raw);
                self.raw = ff::av_buffer_pool_init(size, None);
                self.size = size;
            }
            ensure!(!self.raw.is_null(), "av_buffer_pool_init failed");
            let buffer = Buffer(ff::av_buffer_pool_get(self.raw));
            ensure!(!buffer.0.is_null(), "av_buffer_pool_get failed");
            Ok(buffer)
        }
    }
}
impl Drop for ChromaPool {
    fn drop(&mut self) {
        unsafe { ff::av_buffer_pool_uninit(&mut self.raw) };
    }
}
struct Buffer(*mut ff::AVBufferRef);
// SAFETY: uniquely acquired from AVBufferPool, then immutable; unref is thread-safe.
unsafe impl Send for Buffer {}
unsafe impl Sync for Buffer {}
impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe { ff::av_buffer_unref(&mut self.0) };
    }
}
enum Storage {
    Frame(Arc<CpuFrame>, usize),
    Buffer(Buffer),
    Owned(Vec<u8>),
}

/// A CPU plane with its original row stride. Deref retains the old packed slice
/// interface for screenshots/recording, materializing at most once if padded.
pub struct CpuPlane {
    storage: Storage,
    stride: usize,
    width: usize,
    height: usize,
    packed: OnceLock<Vec<u8>>,
}
impl CpuPlane {
    pub(super) fn from_frame(
        frame: Arc<CpuFrame>,
        plane: usize,
        width: usize,
        height: usize,
    ) -> Result<Self> {
        unsafe {
            let f = &*frame.ptr();
            validate_plane(f, plane, width, height)?;
            if f.linesize[plane] < 0 {
                let mut packed = vec![0; width * height];
                copy_plane(&mut packed, width, height, f.data[plane], f.linesize[plane])?;
                return Ok(Self::owned(packed, width, height));
            }
            Ok(Self {
                stride: f.linesize[plane] as usize,
                width,
                height,
                storage: Storage::Frame(frame, plane),
                packed: OnceLock::new(),
            })
        }
    }
    pub(super) fn interleave(
        frame: &CpuFrame,
        width: usize,
        height: usize,
        pool: &mut ChromaPool,
    ) -> Result<Self> {
        unsafe {
            let f = &*frame.ptr();
            validate_plane(f, 1, width, height)?;
            validate_plane(f, 2, width, height)?;
            let buffer = pool.get(width * height * 2)?;
            for row in 0..height {
                let u = f.data[1].offset(row as isize * f.linesize[1] as isize);
                let v = f.data[2].offset(row as isize * f.linesize[2] as isize);
                let dst = (*buffer.0).data.add(row * width * 2);
                for col in 0..width {
                    *dst.add(col * 2) = *u.add(col);
                    *dst.add(col * 2 + 1) = *v.add(col);
                }
            }
            Ok(Self {
                storage: Storage::Buffer(buffer),
                stride: width * 2,
                width: width * 2,
                height,
                packed: OnceLock::new(),
            })
        }
    }
    pub(super) fn owned(data: Vec<u8>, width: usize, height: usize) -> Self {
        Self {
            storage: Storage::Owned(data),
            stride: width,
            width,
            height,
            packed: OnceLock::new(),
        }
    }
    /// Borrow for Queue::write_texture; use bytes_per_row verbatim (no 256-byte
    /// repacking is needed by that API). Includes no trailing last-row padding.
    pub fn upload(&self) -> (&[u8], u32) {
        let data = match &self.storage {
            Storage::Owned(data) => return (data, self.stride as u32),
            Storage::Frame(frame, plane) => unsafe { (*frame.ptr()).data[*plane] },
            Storage::Buffer(buffer) => unsafe { (*buffer.0).data },
        };
        let size = (self.height - 1) * self.stride + self.width;
        // SAFETY: validate_plane checked the full span in the retained AVBuffer;
        // pooled chroma initializes every byte, and all storage is immutable.
        (
            unsafe { std::slice::from_raw_parts(data, size) },
            self.stride as u32,
        )
    }
}
impl Deref for CpuPlane {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        let (data, stride) = self.upload();
        if stride as usize == self.width {
            return data;
        }
        self.packed.get_or_init(|| {
            let mut packed = Vec::with_capacity(self.width * self.height);
            for row in data.chunks(stride as usize) {
                packed.extend_from_slice(&row[..self.width]);
            }
            packed
        })
    }
}
// Retains inference for callers constructing synthetic pictures with collect().
impl FromIterator<u8> for CpuPlane {
    fn from_iter<T: IntoIterator<Item = u8>>(iter: T) -> Self {
        let data: Vec<_> = iter.into_iter().collect();
        let width = data.len();
        Self::owned(data, width, 1)
    }
}

unsafe fn validate_plane(f: &ff::AVFrame, plane: usize, width: usize, height: usize) -> Result<()> {
    let stride = f.linesize[plane];
    ensure!(
        width > 0
            && height > 0
            && !f.data[plane].is_null()
            && stride.unsigned_abs() as usize >= width,
        "invalid FFmpeg plane stride"
    );
    let span = (height - 1)
        .checked_mul(stride.unsigned_abs() as usize)
        .and_then(|v| v.checked_add(width))
        .ok_or_else(|| anyhow::anyhow!("plane span overflow"))?;
    // av_frame_get_plane_buffer only inspects a refcounted software frame.
    let buffer =
        unsafe { ff::av_frame_get_plane_buffer(ptr::from_ref(f).cast_mut(), plane as i32) };
    ensure!(!buffer.is_null(), "FFmpeg plane has no refcounted buffer");
    let first = if stride < 0 {
        (f.data[plane] as usize).checked_sub(span - width)
    } else {
        Some(f.data[plane] as usize)
    };
    let offset = first.and_then(|p| p.checked_sub(unsafe { (*buffer).data } as usize));
    ensure!(
        offset
            .and_then(|v| v.checked_add(span))
            .is_some_and(|end| end <= unsafe { (*buffer).size }),
        "FFmpeg plane exceeds its buffer"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nv12_frame() -> Frame {
        let frame = Frame::new().unwrap();
        unsafe {
            let f = &mut *frame.0;
            f.format = ff::AVPixelFormat::AV_PIX_FMT_NV12 as i32;
            f.width = 5;
            f.height = 3;
            assert_eq!(ff::av_frame_get_buffer(frame.0, 32), 0);
            for (plane, rows) in [(0, 3), (1, 2)] {
                ptr::write_bytes(f.data[plane], 99, f.linesize[plane] as usize * rows);
            }
            for row in 0..3 {
                for col in 0..5 {
                    *f.data[0].add(row * f.linesize[0] as usize + col) = (row * 5 + col) as u8;
                }
            }
        }
        frame
    }

    #[test]
    fn upload_keeps_native_stride_and_packed_readback_is_lazy() {
        let frame = nv12_frame();
        let cpu = unsafe { CpuFrame::retain(frame.0) }.unwrap();
        let y = CpuPlane::from_frame(cpu.clone(), 0, 5, 3).unwrap();
        let uv = CpuPlane::from_frame(cpu, 1, 6, 2).unwrap();
        drop(frame);
        assert_eq!(y.upload().1, 32);
        assert_eq!(y.upload().0.len(), 2 * 32 + 5);
        assert!(
            y.packed.get().is_none(),
            "upload must not create a packed copy"
        );
        assert_eq!(&*y, &(0..15).collect::<Vec<_>>());
        assert_eq!(y.packed.get().unwrap().len(), 15);
        assert_eq!(&*uv, &[99; 12]);
        fn send_sync<T: Send + Sync>() {}
        send_sync::<DecodedPicture>();
    }

    #[test]
    fn negative_stride_keeps_visual_row_order_after_frame_release() {
        let frame = nv12_frame();
        unsafe {
            let f = &mut *frame.0;
            f.data[0] = f.data[0].add(2 * f.linesize[0] as usize);
            f.linesize[0] = -f.linesize[0];
        }
        let cpu = unsafe { CpuFrame::retain(frame.0) }.unwrap();
        let y = CpuPlane::from_frame(cpu, 0, 5, 3).unwrap();
        drop(frame);
        assert_eq!(y.upload().1, 5);
        assert_eq!(&*y, &[10, 11, 12, 13, 14, 5, 6, 7, 8, 9, 0, 1, 2, 3, 4]);
    }

    #[test]
    fn rejects_plane_span_outside_retained_buffer() {
        let frame = nv12_frame();
        unsafe {
            (*frame.0).linesize[0] = i32::MAX;
        }
        let cpu = unsafe { CpuFrame::retain(frame.0) }.unwrap();
        assert!(CpuPlane::from_frame(cpu, 0, 5, 3).is_err());
    }

    #[test]
    fn download_allocation_returns_only_after_both_planes_are_released() {
        let pool = Arc::new(DownloadPool::default());
        let cpu = Arc::new(CpuFrame {
            frame: Some(nv12_frame()),
            pool: Some(pool.clone()),
        });
        let y = CpuPlane::from_frame(cpu.clone(), 0, 5, 3).unwrap();
        let uv = CpuPlane::from_frame(cpu.clone(), 1, 6, 2).unwrap();
        drop(cpu);
        drop(y);
        assert!(pool.0.lock().unwrap().is_empty());
        assert_eq!(&*uv, &[99; 12]);
        drop(uv);
        assert_eq!(pool.0.lock().unwrap().len(), 1);
    }

    #[test]
    fn planar_interleave_matches_legacy_for_odd_sizes_and_survives_pool_drop() {
        let frame = Frame::new().unwrap();
        unsafe {
            let f = &mut *frame.0;
            f.format = ff::AVPixelFormat::AV_PIX_FMT_YUV420P as i32;
            f.width = 5;
            f.height = 3;
            assert_eq!(ff::av_frame_get_buffer(frame.0, 32), 0);
            for (plane, rows) in [(0, 3), (1, 2), (2, 2)] {
                ptr::write_bytes(
                    f.data[plane],
                    90 + plane as u8,
                    f.linesize[plane] as usize * rows,
                );
            }
            for row in 0..2 {
                for col in 0..3 {
                    *f.data[1].add(row * f.linesize[1] as usize + col) = (10 + row * 3 + col) as u8;
                    *f.data[2].add(row * f.linesize[2] as usize + col) =
                        (100 + row * 3 + col) as u8;
                }
            }
            f.data[2] = f.data[2].add(f.linesize[2] as usize);
            f.linesize[2] = -f.linesize[2];
            let cpu = CpuFrame::retain(frame.0).unwrap();
            let mut pool = ChromaPool::default();
            let first = CpuPlane::interleave(&cpu, 3, 2, &mut pool).unwrap();
            let second = CpuPlane::interleave(&cpu, 3, 2, &mut pool).unwrap();
            let (_, legacy) = super::super::bench::legacy_planes(f).unwrap();
            assert_eq!(&*first, &*legacy);
            drop(pool);
            drop(frame);
            drop(cpu);
            assert_eq!(
                &*second,
                &[10, 103, 11, 104, 12, 105, 13, 100, 14, 101, 15, 102]
            );
        }
    }
}
