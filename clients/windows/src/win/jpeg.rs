//! JPEG encoding with the Windows Imaging Component: part of Windows, so no
//! third-party encoder ships in the client.

use std::cell::RefCell;
use std::mem::ManuallyDrop;

use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR, IWICBitmapFrameEncode,
    IWICImagingFactory, WICBitmapEncoderNoCache,
};
use windows::Win32::System::Com::StructuredStorage::{CreateStreamOnHGlobal, IPropertyBag2, PROPBAG2};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, STATFLAG_NONAME, STATSTG, STREAM_SEEK_SET};
use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_R4};
use windows::core::{GUID, PWSTR, w};

use crate::frame::{Bgra, adaptive_max_edge, available_ram_mb, to_bgr24_into};

/// Same quality as the macOS client's frames.
pub const QUALITY: f32 = 0.7;
const LOW_RAM_SCRATCH_CAP: usize = 4 * 1024 * 1024;

pub struct Jpeg {
    factory: IWICImagingFactory,
    scratch: RefCell<Vec<u8>>,
}

fn err(what: &str) -> impl Fn(windows::core::Error) -> String + '_ {
    move |e| format!("jpeg: {what}: {e}")
}

impl Jpeg {
    pub fn new() -> Result<Jpeg, String> {
        // SAFETY: COM is initialized on this thread by win::init.
        let factory = unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
            .map_err(err("factory"))?;
        Ok(Jpeg {
            factory,
            scratch: RefCell::new(Vec::new()),
        })
    }

    pub fn encode(&self, img: &Bgra) -> Result<Vec<u8>, String> {
        let mut rows = self.scratch.borrow_mut();
        let stride = to_bgr24_into(img, &mut rows);
        // SAFETY: every pointer below is valid for its call; COM objects are
        // released when they drop.
        unsafe {
            let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true).map_err(err("stream"))?;
            let encoder = self
                .factory
                .CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())
                .map_err(err("encoder"))?;
            encoder
                .Initialize(&stream, WICBitmapEncoderNoCache)
                .map_err(err("init"))?;
            let mut frame: Option<IWICBitmapFrameEncode> = None;
            let mut props: Option<IPropertyBag2> = None;
            encoder.CreateNewFrame(&mut frame, &mut props).map_err(err("frame"))?;
            let frame = frame.ok_or("jpeg: no frame")?;
            if let Some(props) = &props {
                let name = w!("ImageQuality");
                let bag = PROPBAG2 {
                    pstrName: PWSTR(name.as_ptr() as *mut u16),
                    ..Default::default()
                };
                let value = VARIANT {
                    Anonymous: VARIANT_0 {
                        Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                            vt: VT_R4,
                            Anonymous: VARIANT_0_0_0 { fltVal: QUALITY },
                            ..Default::default()
                        }),
                    },
                };
                props.Write(1, &bag, &value).map_err(err("quality"))?;
            }
            frame.Initialize(props.as_ref()).map_err(err("frame init"))?;
            frame.SetSize(img.width, img.height).map_err(err("size"))?;
            let mut format: GUID = GUID_WICPixelFormat24bppBGR;
            frame.SetPixelFormat(&mut format).map_err(err("format"))?;
            if format != GUID_WICPixelFormat24bppBGR {
                return Err("jpeg: encoder refused 24-bit BGR".into());
            }
            frame.WritePixels(img.height, stride, &rows).map_err(err("pixels"))?;
            frame.Commit().map_err(err("frame commit"))?;
            encoder.Commit().map_err(err("commit"))?;

            let mut stat = STATSTG::default();
            stream.Stat(&mut stat, STATFLAG_NONAME).map_err(err("stat"))?;
            let len = usize::try_from(stat.cbSize).map_err(|_| "jpeg: too large")?;
            stream.Seek(0, STREAM_SEEK_SET, None).map_err(err("seek"))?;
            let mut out = vec![0u8; len];
            let mut read = 0u32;
            stream
                .Read(out.as_mut_ptr().cast(), len as u32, Some(&mut read))
                .ok()
                .map_err(err("read"))?;
            out.truncate(read as usize);
            if out.len() < 4 || out[..2] != [0xFF, 0xD8] {
                return Err("jpeg: encoder wrote no JPEG".into());
            }
            drop(rows);
            // Release oversized scratch memory when the machine is low on RAM.
            if adaptive_max_edge(available_ram_mb()) <= 1024 {
                let mut buf = self.scratch.borrow_mut();
                if buf.capacity() > LOW_RAM_SCRATCH_CAP {
                    buf.clear();
                    buf.shrink_to(0);
                }
            }
            Ok(out)
        }
    }
}
