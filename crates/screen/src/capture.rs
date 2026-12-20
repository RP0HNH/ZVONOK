//! Захват рабочего стола: DXGI Desktop Duplication — кадр берётся с GPU сразу
//! после композиции, без опроса скриншотов. BGRA читается через staging-текстуру;
//! конверсия в NV12 выполняется на CPU.

use anyhow::{bail, Context, Result};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
    DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput, IDXGIOutput1,
    IDXGIOutputDuplication, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO,
};

pub struct Frame {
    pub bgra: Vec<u8>,
    pub width: usize,
    pub height: usize,
    /// Позиция курсора в координатах кадра и видимость (рисуется зрителем).
    pub cursor: Option<(i32, i32)>,
}

pub struct Capture {
    _device: ID3D11Device,
    context: ID3D11DeviceContext,
    dup: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    pub width: usize,
    pub height: usize,
    pub bounds: (i32, i32, i32, i32),
}

// Захват живёт в одном выделенном потоке; D3D11 immediate context не
// разделяется между потоками.
unsafe impl Send for Capture {}

impl Capture {
    /// Основной монитор (DesktopCoordinates начинаются с 0,0).
    pub fn primary() -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let mut chosen: Option<(IDXGIAdapter1, IDXGIOutput1)> = None;
            let mut ai = 0;
            while let Ok(adapter) = factory.EnumAdapters1(ai) {
                ai += 1;
                let mut oi = 0;
                while let Ok(output) = adapter.EnumOutputs(oi) {
                    oi += 1;
                    let out1: IDXGIOutput1 = output.cast()?;
                    let desc = output.GetDesc()?;
                    if desc.AttachedToDesktop.as_bool()
                        && desc.DesktopCoordinates.left == 0
                        && desc.DesktopCoordinates.top == 0
                    {
                        chosen = Some((adapter.clone(), out1));
                        break;
                    }
                }
                if chosen.is_some() {
                    break;
                }
            }
            let (adapter, output1) = chosen.context("не найден активный монитор")?;
            let output: IDXGIOutput = output1.cast()?;
            let desc = output.GetDesc()?;
            let w = (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left) as usize;
            let h = (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top) as usize;
            if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY {
                bail!("повёрнутые мониторы пока не поддерживаются");
            }
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device: ID3D11Device = device.context("D3D11 device")?;
            let context: ID3D11DeviceContext = context.context("D3D11 context")?;
            let dup = output1.DuplicateOutput(&device)?;
            let mut staging = None;
            device.CreateTexture2D(
                &D3D11_TEXTURE2D_DESC {
                    Width: w as u32,
                    Height: h as u32,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                },
                None,
                Some(&mut staging),
            )?;
            let staging: ID3D11Texture2D = staging.context("staging-текстура")?;
            Ok(Self {
                _device: device,
                context,
                dup,
                staging,
                width: w,
                height: h,
                bounds: (
                    desc.DesktopCoordinates.left,
                    desc.DesktopCoordinates.top,
                    desc.DesktopCoordinates.right,
                    desc.DesktopCoordinates.bottom,
                ),
            })
        }
    }

    /// Ожидает новый кадр до timeout_ms; None — изменений не было.
    pub fn frame(&mut self, timeout_ms: u32) -> Result<Option<Frame>> {
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            match self
                .dup
                .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
            {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                    bail!("доступ к рабочему столу потерян (смена режима/сеанса)")
                }
                Err(e) => return Err(e).context("AcquireNextFrame"),
            }
            let result = (|| -> Result<Frame> {
                let res = resource.context("пустой кадр")?;
                let tex: ID3D11Texture2D = res.cast()?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                tex.GetDesc(&mut desc);
                let mut cur = D3D11_TEXTURE2D_DESC::default();
                self.staging.GetDesc(&mut cur);
                // HDR/10-bit кадр копируем в staging того же формата, иначе
                // CopyResource между разными форматами даёт мусор/мерцание.
                let staging = if desc.Format == cur.Format {
                    self.staging.clone()
                } else {
                    let mut d = desc;
                    d.Usage = D3D11_USAGE_STAGING;
                    d.BindFlags = 0;
                    d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                    d.MiscFlags = 0;
                    let mut st = None;
                    self._device.CreateTexture2D(&d, None, Some(&mut st))?;
                    st.context("staging HDR")?
                };
                self.context.CopyResource(&staging, &tex);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                self.context
                    .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
                let bgra = read_bgra(
                    mapped.pData as *const u8,
                    mapped.RowPitch as usize,
                    self.width,
                    self.height,
                    desc.Format,
                );
                self.context.Unmap(&staging, 0);
                let cursor = if info.PointerPosition.Visible.as_bool() {
                    Some((
                        info.PointerPosition.Position.x,
                        info.PointerPosition.Position.y,
                    ))
                } else {
                    None
                };
                Ok(Frame {
                    bgra,
                    width: self.width,
                    height: self.height,
                    cursor,
                })
            })();
            let _ = self.dup.ReleaseFrame();
            result.map(Some)
        }
    }
}

fn half_to_f32(h: u16) -> f32 {
    let sign = ((h >> 15) & 1) as u32;
    let exp = ((h >> 10) & 0x1f) as u32;
    let frac = (h & 0x3ff) as u32;
    let bits = match exp {
        0 => {
            if frac == 0 {
                sign << 31
            } else {
                // субнормальное half -> нормальное float
                let mut e = -1i32;
                let mut f = frac;
                while f & 0x400 == 0 {
                    f <<= 1;
                    e -= 1;
                }
                let f = (f & 0x3ff) << 13;
                (sign << 31) | (((127 - 15 + e + 1) as u32) << 23) | f
            }
        }
        0x1f => (sign << 31) | 0x7f80_0000 | (frac << 13),
        _ => (sign << 31) | ((exp + 127 - 15) << 23) | (frac << 13),
    };
    f32::from_bits(bits)
}

/// Линейный свет -> SDR-байт с мягким тональным отображением (HDR не слепит).
fn tonemap_u8(v: f32) -> u8 {
    let x = v.max(0.0);
    let mapped = x / (1.0 + x); // Reinhard
    let srgb = if mapped <= 0.0031308 {
        mapped * 12.92
    } else {
        1.055 * mapped.powf(1.0 / 2.4) - 0.055
    };
    (srgb.clamp(0.0, 1.0) * 255.0) as u8
}

/// Читает кадр произвольного формата DXGI в BGRA8.
fn read_bgra(
    data: *const u8,
    pitch: usize,
    w: usize,
    h: usize,
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
) -> Vec<u8> {
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        let row = unsafe { data.add(y * pitch) };
        for x in 0..w {
            let o = (y * w + x) * 4;
            unsafe {
                match format {
                    DXGI_FORMAT_R16G16B16A16_FLOAT => {
                        let p = row.add(x * 8) as *const u16;
                        let r = half_to_f32(*p);
                        let g = half_to_f32(*p.add(1));
                        let b = half_to_f32(*p.add(2));
                        out[o] = tonemap_u8(b);
                        out[o + 1] = tonemap_u8(g);
                        out[o + 2] = tonemap_u8(r);
                        out[o + 3] = 255;
                    }
                    DXGI_FORMAT_R10G10B10A2_UNORM => {
                        let v = *(row.add(x * 4) as *const u32);
                        out[o] = ((v >> 20) & 0x3ff) as u8 >> 2; // B
                        out[o + 1] = ((v >> 10) & 0x3ff) as u8 >> 2; // G
                        out[o + 2] = (v & 0x3ff) as u8 >> 2; // R
                        out[o + 3] = 255;
                    }
                    DXGI_FORMAT_R8G8B8A8_UNORM => {
                        let p = row.add(x * 4);
                        out[o] = *p.add(2);
                        out[o + 1] = *p.add(1);
                        out[o + 2] = *p;
                        out[o + 3] = 255;
                    }
                    _ => {
                        let p = row.add(x * 4);
                        std::ptr::copy_nonoverlapping(p, out[o..].as_mut_ptr(), 4);
                        out[o + 3] = 255;
                    }
                }
            }
        }
    }
    out
}
