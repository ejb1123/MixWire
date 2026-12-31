//! Desktop, window and tray use the same vector artwork at native sizes.
use eframe::egui;

fn decode(bytes: &[u8]) -> egui::IconData {
    eframe::icon_data::from_png_bytes(bytes).expect("invalid bundled MixWire icon")
}

pub fn window() -> egui::IconData {
    decode(include_bytes!("../packaging/icons/256.png"))
}

pub fn header(ctx: &egui::Context) -> egui::TextureHandle {
    let image = decode(include_bytes!("../packaging/icons/64.png"));
    ctx.load_texture(
        "MixWire",
        egui::ColorImage::from_rgba_unmultiplied([64, 64], &image.rgba),
        egui::TextureOptions::LINEAR,
    )
}

#[cfg(target_os = "linux")]
pub fn tray() -> Vec<ksni::Icon> {
    let sizes: &[&[u8]] = &[
        include_bytes!("../packaging/icons/16.png"),
        include_bytes!("../packaging/icons/22.png"),
        include_bytes!("../packaging/icons/24.png"),
        include_bytes!("../packaging/icons/32.png"),
        include_bytes!("../packaging/icons/48.png"),
        include_bytes!("../packaging/icons/64.png"),
    ];
    sizes
        .iter()
        .map(|bytes| {
            let mut icon = decode(bytes);
            // StatusNotifierItem uses ARGB in network byte order.
            for pixel in icon.rgba.chunks_exact_mut(4) {
                pixel.rotate_right(1);
            }
            ksni::Icon {
                width: icon.width as i32,
                height: icon.height as i32,
                data: icon.rgba,
            }
        })
        .collect()
}

#[cfg(target_os = "linux")]
#[test]
fn icon_sizes_and_tray_alpha() {
    assert_eq!(window().width, 256);
    for (icon, size) in tray().iter().zip([16, 22, 24, 32, 48, 64]) {
        assert_eq!((icon.width, icon.height), (size, size));
        assert_eq!(icon.data[0], 0);
        assert_eq!(icon.data[(size * size / 2 + size / 2) as usize * 4], 255);
    }
}
