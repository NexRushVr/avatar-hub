use std::error::Error;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::rc::Rc;

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{self, Platform, WindowAdapter};
use slint::{PhysicalSize, PlatformError};

struct Offscreen(Rc<MinimalSoftwareWindow>);

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

pub fn install() -> Result<Rc<MinimalSoftwareWindow>, platform::SetPlatformError> {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    platform::set_platform(Box::new(Offscreen(window.clone())))?;
    Ok(window)
}

pub fn write_png(
    window: &MinimalSoftwareWindow,
    size: PhysicalSize,
    path: &Path,
) -> Result<(), Box<dyn Error>> {
    window.set_size(size);
    platform::update_timers_and_animations();
    let frame = window.take_snapshot()?;
    let mut file = BufWriter::new(File::create(path)?);
    PngEncoder::new_with_quality(&mut file, CompressionType::Fast, FilterType::Sub).write_image(
        frame.as_bytes(),
        frame.width(),
        frame.height(),
        ExtendedColorType::Rgba8,
    )?;
    file.flush()?;
    Ok(())
}
