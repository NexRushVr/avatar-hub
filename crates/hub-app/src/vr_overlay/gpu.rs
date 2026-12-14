use std::ffi::c_void;

use slint::platform::software_renderer::PremultipliedRgbaColor;
use windows::core::{Interface, Result};
use windows::Win32::Foundation::{E_POINTER, HMODULE};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory6, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
};

pub struct Gpu {
    texture: ID3D11Texture2D,
    context: ID3D11DeviceContext,
    _device: ID3D11Device,
    width: u32,
    height: u32,
}

impl Gpu {
    pub fn new(width: u32, height: u32) -> Result<Gpu> {
        let (device, context) = create_device()?;
        Self::from_device(device, context, width, height)
    }

    fn from_device(
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        width: u32,
        height: u32,
    ) -> Result<Gpu> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }?;
        Ok(Self {
            texture: texture.ok_or(E_POINTER)?,
            context,
            _device: device,
            width,
            height,
        })
    }

    pub fn upload(&self, rgba: &[PremultipliedRgbaColor]) {
        assert_eq!(rgba.len(), self.width as usize * self.height as usize);
        // Slint's repr(C) pixels are four RGBA bytes, with the top row first.
        unsafe {
            self.context.UpdateSubresource(
                &self.texture,
                0,
                None,
                rgba.as_ptr().cast(),
                self.width * 4,
                0,
            );
            self.context.Flush();
        }
    }

    pub fn raw_texture(&self) -> *mut c_void {
        self.texture.as_raw()
    }
}

/// The high-performance GPU, where SteamVR's compositor runs. On a PC that also has an
/// integrated GPU, the default adapter can be the integrated one, and the compositor
/// cannot open a texture made there.
fn high_performance_adapter() -> Option<IDXGIAdapter> {
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory1().ok()?;
        factory
            .EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
            .ok()
    }
}

fn create_device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let adapter = high_performance_adapter();
    let driver = if adapter.is_some() {
        D3D_DRIVER_TYPE_UNKNOWN
    } else {
        D3D_DRIVER_TYPE_HARDWARE
    };
    let (mut device, mut context) = (None, None);
    unsafe {
        D3D11CreateDevice(
            adapter.as_ref(),
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }?;
    Ok((device.ok_or(E_POINTER)?, context.ok_or(E_POINTER)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_USAGE_STAGING,
    };

    #[test]
    fn gpu_upload_roundtrip() {
        const WIDTH: u32 = 64;
        const HEIGHT: u32 = 32;
        let (device, context) = match create_device() {
            Ok(device) => device,
            Err(error) => {
                eprintln!("gpu_upload_roundtrip skipped: D3D11CreateDevice failed ({error})");
                return;
            }
        };
        let gpu = Gpu::from_device(device, context, WIDTH, HEIGHT).unwrap();
        let mut rgba = Vec::new();
        let mut expected = Vec::new();
        for y in 0..HEIGHT as u8 {
            for x in 0..WIDTH as u8 {
                let [red, green, blue, alpha] = [x, y, x ^ y, 128 + x + y];
                rgba.push(PremultipliedRgbaColor {
                    red,
                    green,
                    blue,
                    alpha,
                });
                expected.extend_from_slice(&[red, green, blue, alpha]);
            }
        }
        gpu.upload(&rgba);

        let desc = D3D11_TEXTURE2D_DESC {
            Width: WIDTH,
            Height: HEIGHT,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            ..Default::default()
        };
        let mut staging = None;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let mut actual = Vec::with_capacity(expected.len());
        unsafe {
            gpu._device
                .CreateTexture2D(&desc, None, Some(&mut staging))
                .unwrap();
            let staging = staging.unwrap();
            gpu.context.CopyResource(&staging, &gpu.texture);
            gpu.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .unwrap();
            for y in 0..HEIGHT as usize {
                let row = mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize);
                actual.extend_from_slice(std::slice::from_raw_parts(row, WIDTH as usize * 4));
            }
            gpu.context.Unmap(&staging, 0);
        }
        assert_eq!(actual, expected);
    }
}
