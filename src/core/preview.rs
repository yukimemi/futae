//! What the preview shows for a file. Reads no more of it than that takes.

use std::{
    fs::{self, File},
    io::{self, Cursor, Read, Seek},
    path::Path,
};

use encoding_rs::{EUC_JP, Encoding, SHIFT_JIS, WINDOWS_1252};
use fast_image_resize::{FilterType, ResizeAlg, ResizeOptions, Resizer};
use heifer::FileTypeResult;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage};

use super::{
    human_size, items,
    pane::{ListOptions, list},
};

const TEXT_BYTES: u64 = 256 * 1024;
/// Laying out a line costs time for all of it, and minified files are one line.
const LINE_CHARS: usize = 4000;
const SVG_BYTES: u64 = 4 * 1024 * 1024;
/// More pixels than a pane has.
const IMAGE_SIDE: u32 = 2048;
/// Those `image` doesn't know.
const OTHER_IMAGES: [&str; 4] = ["heic", "heif", "hif", "svg"];

pub struct Preview {
    /// Size, encoding and the like, for the header.
    pub note: String,
    pub body: Body,
}

pub enum Body {
    Lines(Vec<String>),
    /// Uncompressed: it is only on its way to the screen.
    Tiff(Vec<u8>),
    Svg(Vec<u8>),
    Message(String),
}

/// Whether it is worth reading ahead, going by the name only.
pub fn is_image_name(path: &Path) -> bool {
    ImageFormat::from_path(path).is_ok_and(|format| format.reading_enabled())
        || path.extension().is_some_and(|extension| {
            OTHER_IMAGES
                .iter()
                .any(|other| extension.eq_ignore_ascii_case(other))
        })
}

pub fn load(path: &Path, options: ListOptions) -> Preview {
    read(path, options).unwrap_or_else(|error| Preview {
        note: String::new(),
        body: Body::Message(error.to_string()),
    })
}

fn read(path: &Path, options: ListOptions) -> io::Result<Preview> {
    let metadata = fs::metadata(path)?;
    if metadata.is_dir() {
        let entries = list(path, options)?;
        let names = entries.iter().map(|entry| {
            let slash = if entry.is_dir { "/" } else { "" };
            format!("{}{slash}", entry.name)
        });
        return Ok(Preview {
            note: items(entries.len()),
            body: Body::Lines(names.collect()),
        });
    }
    let size = human_size(metadata.len());
    let message = |text: &str| Preview {
        note: size.clone(),
        body: Body::Message(text.into()),
    };
    // Opening a pipe would wait for its other end.
    if !metadata.is_file() {
        return Ok(message("not a regular file"));
    }
    if is_online_only(&metadata) {
        return Ok(message("online only; not downloaded for the preview"));
    }
    let is_svg = path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("svg"));
    if is_svg && metadata.len() <= SVG_BYTES {
        return Ok(Preview {
            note: size,
            body: Body::Svg(fs::read(path)?),
        });
    }

    let mut head = Vec::new();
    File::open(path)?.take(TEXT_BYTES).read_to_end(&mut head)?;
    let mut broken = None;
    let image = if is_heif(&head) {
        Some(read_heif(path, metadata.len()))
    } else if image::guess_format(&head).is_ok_and(|format| format.reading_enabled()) {
        Some(read_image(path))
    } else {
        None
    };
    if let Some(image) = image {
        match image {
            Ok((tiff, width, height)) => {
                return Ok(Preview {
                    note: format!("{width} × {height}  {size}"),
                    body: Body::Tiff(tiff),
                });
            }
            // Text can start like an image: two letters are enough for BMP.
            Err(error) => broken = Some(error),
        }
    }
    let truncated = metadata.len() > head.len() as u64;
    Ok(match decode(&head, truncated) {
        Some((text, encoding)) => Preview {
            note: if truncated {
                format!("{encoding}  first {} of {size}", human_size(TEXT_BYTES))
            } else {
                format!("{encoding}  {size}")
            },
            body: Body::Lines(text.lines().map(display_line).collect()),
        },
        None => match broken {
            Some(error) => message(&error.to_string()),
            None => message("binary file"),
        },
    })
}

/// Files of OneDrive and the like that are downloaded by reading them.
#[cfg(windows)]
fn is_online_only(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;
    const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    metadata.file_attributes() & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)
        != 0
}

#[cfg(not(windows))]
fn is_online_only(_: &fs::Metadata) -> bool {
    false
}

/// Goes by the brand: videos start with `ftyp` too.
fn is_heif(head: &[u8]) -> bool {
    // With less than the brand to go by, the answer would be "maybe".
    head.len() >= 12
        && matches!(
            heifer::check_file_type(head),
            FileTypeResult::Supported | FileTypeResult::MayBe
        )
}

/// Like `read_image`, for HEIC and HEIF.
fn read_heif(path: &Path, len: u64) -> anyhow::Result<(Vec<u8>, u32, u32)> {
    let budget = Limits::default().max_alloc.unwrap_or(u64::MAX);
    // heifer reads what the image needs, up to twice the file, and copies it once more before
    // decoding, outside the memory cap.
    if len > budget / 4 {
        anyhow::bail!("too large to preview");
    }
    let mut file = File::open(path)?;
    let info = heifer::read_info_reader(&file)?;
    file.rewind()?;
    let options = heifer::Options::new()
        .with_max_memory_bytes(budget)
        .with_fallback_to_coded_color(true);
    // Turned as the container says. The Exif orientation repeats that and must not be applied.
    let image = heifer::decode_reader_preview_rgba8(
        &file,
        &heifer::PreviewOptions::new(IMAGE_SIDE, IMAGE_SIDE).with_decode_options(options),
    )?;
    let image = RgbaImage::from_raw(image.width, image.height, image.data)
        .expect("four bytes for each pixel");
    Ok((to_tiff(&image)?, info.width, info.height))
}

/// The image upright and no larger than needed, as TIFF, and its real dimensions.
fn read_image(path: &Path) -> anyhow::Result<(Vec<u8>, u32, u32)> {
    let mut decoder = ImageReader::open(path)?
        .with_guessed_format()?
        .into_decoder()?;
    let orientation = decoder.orientation()?;
    let mut image = DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    let (width, height) = (image.width(), image.height());
    if width.max(height) > IMAGE_SIDE {
        image = shrink(image);
    }
    Ok((to_tiff(&image.into_rgba8())?, width, height))
}

fn to_tiff(image: &RgbaImage) -> image::ImageResult<Vec<u8>> {
    let mut tiff = Vec::new();
    image.write_to(&mut Cursor::new(&mut tiff), ImageFormat::Tiff)?;
    Ok(tiff)
}

/// To `IMAGE_SIDE` on the longer side. `image` has this too, but takes many times as long.
fn shrink(image: DynamicImage) -> DynamicImage {
    let scale = f64::from(IMAGE_SIDE) / f64::from(image.width().max(image.height()));
    let side = |side: u32| ((f64::from(side) * scale).round() as u32).max(1);
    let mut small = DynamicImage::new_rgba8(side(image.width()), side(image.height()));
    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Bilinear));
    Resizer::new()
        .resize(
            &DynamicImage::from(image.into_rgba8()),
            &mut small,
            &options,
        )
        .expect("both are RGBA");
    small
}

/// `None` for binary data. `truncated` data may end within a character.
fn decode(bytes: &[u8], truncated: bool) -> Option<(String, &'static str)> {
    if let Some((encoding, bom)) = Encoding::for_bom(bytes) {
        let (text, _) = encoding.decode_without_bom_handling(&bytes[bom..]);
        return Some((text.into_owned(), encoding.name()));
    }
    if bytes.contains(&0) {
        return None;
    }
    let bytes = match bytes.iter().rposition(|&byte| byte == b'\n') {
        Some(end) if truncated => &bytes[..end],
        _ => bytes,
    };
    match std::str::from_utf8(bytes) {
        Ok(text) => return Some((text.into(), "UTF-8")),
        Err(error) if truncated && error.error_len().is_none() => {
            let text = String::from_utf8_lossy(&bytes[..error.valid_up_to()]);
            return Some((text.into_owned(), "UTF-8"));
        }
        Err(_) => {}
    }
    // Most EUC-JP is valid Shift_JIS too, but reads as a string of half-width katakana.
    let half_width = |text: &str| {
        text.chars()
            .filter(|c| ('\u{ff61}'..='\u{ff9f}').contains(c))
            .count()
    };
    let japanese = [SHIFT_JIS, EUC_JP]
        .into_iter()
        .filter_map(|encoding| {
            let text = encoding.decode_without_bom_handling_and_without_replacement(bytes)?;
            Some((text.into_owned(), encoding.name()))
        })
        .min_by_key(|(text, _)| half_width(text));
    if japanese.is_some() {
        return japanese;
    }
    let is_text = bytes
        .iter()
        .all(|&byte| byte >= b' ' || matches!(byte, b'\t' | b'\n' | b'\r' | 0x0c | 0x1b));
    is_text.then(|| {
        let (text, _) = WINDOWS_1252.decode_without_bom_handling(bytes);
        (text.into_owned(), WINDOWS_1252.name())
    })
}

fn display_line(line: &str) -> String {
    let mut shown = String::with_capacity(line.len());
    let mut chars = line.chars();
    for c in chars.by_ref().take(LINE_CHARS) {
        match c {
            '\t' => shown.push_str("    "),
            c if c.is_control() => shown.push('\u{fffd}'),
            c => shown.push(c),
        }
    }
    if chars.next().is_some() {
        shown.push('…');
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview(name: &str, bytes: &[u8]) -> Preview {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        fs::write(&path, bytes).unwrap();
        load(&path, ListOptions::default())
    }

    fn lines(preview: &Preview) -> &[String] {
        match &preview.body {
            Body::Lines(lines) => lines,
            _ => panic!("not text: {}", preview.note),
        }
    }

    #[test]
    fn detects_japanese_encodings() {
        let text = "議事録を書きました。\nカタカナとabc";
        let (sjis, ..) = SHIFT_JIS.encode(text);
        let (euc, ..) = EUC_JP.encode(text);
        let utf16: Vec<u8> = [0xfeff]
            .into_iter()
            .chain(text.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        for (bytes, name) in [
            (text.as_bytes(), "UTF-8"),
            (&*sjis, "Shift_JIS"),
            (&*euc, "EUC-JP"),
            (&utf16, "UTF-16LE"),
        ] {
            let preview = preview("a.txt", bytes);
            assert!(preview.note.starts_with(name), "{name}: {}", preview.note);
            assert_eq!(lines(&preview), ["議事録を書きました。", "カタカナとabc"]);
        }
    }

    #[test]
    fn a_long_file_is_cut_between_characters() {
        // One line, so there is no line end to cut at, and the limit falls within a character.
        let preview = preview("a.txt", "あ".repeat(100_000).as_bytes());
        assert!(preview.note.contains("first 256K"), "{}", preview.note);
        let [line] = lines(&preview) else { panic!() };
        assert_eq!(line.chars().count(), LINE_CHARS + 1);
        assert!(!line.contains('\u{fffd}'));
    }

    #[test]
    fn text_that_starts_like_an_image_is_text() {
        assert_eq!(
            lines(&preview("a.txt", b"BMW\tis a car")),
            ["BMW    is a car"]
        );
        assert!(lines(&preview("empty", b"")).is_empty());
    }

    #[test]
    fn binary_and_missing_files_are_explained() {
        for preview in [
            preview("a.bin", &[1, 0, 2]),
            load(Path::new("/no/such/file"), ListOptions::default()),
        ] {
            assert!(matches!(preview.body, Body::Message(_)));
        }
    }

    #[test]
    fn heic_is_turned_once_and_converted_to_srgb() {
        // 12×5 pixels, red then blue in Display P3, turned 90° clockwise by the container and
        // with an Exif orientation that says the same.
        let heic = include_bytes!("../testdata/rotated-p3.heic");
        let shown = preview("photo.jpg", heic);
        assert!(shown.note.starts_with("5 × 12"), "{}", shown.note);
        let Body::Tiff(tiff) = shown.body else {
            panic!()
        };
        let image = image::load_from_memory(&tiff).unwrap().into_rgba8();
        assert_eq!(image.dimensions(), (5, 12));
        // P3 (200, 40, 40) lies outside sRGB: red rises and green clips.
        let [red, green, _, alpha] = image.get_pixel(0, 0).0;
        assert!(red > 210 && green < 20 && alpha == 255, "{red} {green}");
        assert!(image.get_pixel(4, 11).0[2] > 190);

        let cut = preview("cut.heic", &heic[..300]);
        assert!(matches!(cut.body, Body::Message(message) if message != "binary file"));
    }

    #[test]
    fn a_heic_too_large_to_buffer_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("huge.heic");
        let file = File::create(&path).unwrap();
        io::Write::write_all(&mut &file, include_bytes!("../testdata/rotated-p3.heic")).unwrap();
        // Sparse where the file system allows it.
        file.set_len(Limits::default().max_alloc.unwrap() / 4 + 1)
            .unwrap();
        let shown = load(&path, ListOptions::default());
        assert!(
            matches!(&shown.body, Body::Message(message) if message == "too large to preview"),
            "{}",
            shown.note
        );
    }

    #[test]
    fn what_only_resembles_heic_is_not_read_as_such() {
        let video = preview("a.mp4", b"\0\0\0\x18ftypisom\0\0\0\0isomhvc1");
        assert!(matches!(video.body, Body::Message(message) if message == "binary file"));
        assert_eq!(
            lines(&preview("a.txt", b"The ftypheic brand")),
            ["The ftypheic brand"]
        );
        let mut png = Vec::new();
        DynamicImage::new_rgb8(3, 2)
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .unwrap();
        assert!(preview("exported.heic", &png).note.starts_with("3 × 2"));
    }

    #[test]
    fn large_images_shrink_but_report_their_size() {
        let mut png = Vec::new();
        DynamicImage::new_rgb8(3000, 1000)
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .unwrap();
        // The content decides, not the name.
        let preview = preview("photo.txt", &png);
        assert!(preview.note.starts_with("3000 × 1000"), "{}", preview.note);
        let Body::Tiff(shown) = preview.body else {
            panic!()
        };
        assert_eq!(image::load_from_memory(&shown).unwrap().width(), IMAGE_SIDE);
    }
}
