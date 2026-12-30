//! File icons: the ones Explorer shows on Windows, two plain ones elsewhere.

use std::sync::Arc;

use gpui::{Image, ImageFormat};

use crate::core::pane::Entry;

#[cfg(windows)]
pub use shell::Icons;

#[cfg(not(windows))]
pub struct Icons {
    directory: Arc<Image>,
    file: Arc<Image>,
}

#[cfg(not(windows))]
impl Icons {
    pub fn new() -> Self {
        // The new name doesn't exist in the gpui release the crates.io build uses.
        #[allow(deprecated)]
        let svg = |body: &str| {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="64" viewBox="0 0 16 16">{body}</svg>"#
            );
            Arc::new(Image::from_bytes(ImageFormat::Svg, svg.into_bytes()))
        };
        Self {
            directory: svg(
                r##"<path fill="#89b4fa" d="M1 4a1.5 1.5 0 0 1 1.5-1.5h3.2L7.5 4.3h6A1.5 1.5 0 0 1 15 5.8V12a1.5 1.5 0 0 1-1.5 1.5h-11A1.5 1.5 0 0 1 1 12z"/>"##,
            ),
            file: svg(
                r##"<path fill="none" stroke="#7f849c" stroke-linejoin="round" d="M3.5 1.5h6l3 3v10h-9zM9.5 1.5v3h3"/>"##,
            ),
        }
    }

    pub fn get(&mut self, entry: &Entry) -> Option<Arc<Image>> {
        Some(if entry.is_dir {
            self.directory.clone()
        } else {
            self.file.clone()
        })
    }
}

#[cfg(windows)]
mod shell {
    use std::{
        collections::{HashMap, HashSet},
        io::Cursor,
        os::windows::ffi::OsStrExt,
        path::PathBuf,
        sync::mpsc,
        time::SystemTime,
    };

    use async_channel::Receiver;
    use windows::{
        Win32::{
            Graphics::Gdi::{
                BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS,
                DeleteDC, DeleteObject, GetDIBits, GetObjectW, HBITMAP, HDC,
            },
            Storage::FileSystem::{
                FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
            },
            System::Ole::OleInitialize,
            UI::{
                Controls::{IImageList, ILD_TRANSPARENT},
                Shell::{
                    SHFILEINFOW, SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW,
                    SHGetImageList, SHIL_EXTRALARGE, SHIL_LARGE, SHIL_SMALL,
                },
                WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO},
            },
        },
        core::PCWSTR,
    };

    use super::*;

    /// Files of these types have icons of their own. Asking for them reads the file.
    const OWN_ICON: &[&str] = &[
        "ani",
        "appref-ms",
        "cpl",
        "cur",
        "exe",
        "ico",
        "lnk",
        "msc",
        "scr",
        "url",
    ];

    #[derive(Clone)]
    enum Request {
        /// By extension, which the shell answers without touching a file.
        Type(String),
        Directory,
        Path(PathBuf),
    }

    pub struct Loaded {
        request: Request,
        /// Position in the system image list. Files with the same icon share it.
        index: i32,
        png: Option<Vec<u8>>,
    }

    #[derive(Default)]
    pub struct Icons {
        directory: Option<i32>,
        types: HashMap<String, Option<i32>>,
        /// With the time of the file, because a rebuilt program can have a new icon.
        paths: HashMap<PathBuf, (Option<SystemTime>, Option<i32>)>,
        images: HashMap<i32, Arc<Image>>,
        requests: Option<mpsc::Sender<Request>>,
    }

    impl Icons {
        /// `size` is in physical pixels.
        pub fn start(size: i32) -> (Self, Receiver<Loaded>) {
            let (requests, queue) = mpsc::channel();
            let (sender, loaded) = async_channel::unbounded();
            // Its own thread: shell extensions run arbitrary code, and drives can be slow.
            let thread = std::thread::Builder::new()
                .name("icons".into())
                .spawn(move || work(&queue, &sender, size));
            if let Err(error) = thread {
                eprintln!("icon thread: {error}");
            }
            requests.send(Request::Directory).ok();
            let icons = Self {
                requests: Some(requests),
                ..Self::default()
            };
            (icons, loaded)
        }

        /// The icon of the entry, or of its type until its own is there.
        pub fn get(&mut self, entry: &Entry) -> Option<Arc<Image>> {
            let requests = self.requests.as_ref()?;
            let extension = if entry.is_dir {
                String::new()
            } else {
                let extension = entry.path.extension().unwrap_or_default();
                extension.to_string_lossy().to_lowercase()
            };
            let own = if entry.is_dir || OWN_ICON.contains(&&*extension) {
                match self.paths.get(&entry.path) {
                    Some((modified, index)) if *modified == entry.modified => *index,
                    known => {
                        let old = known.and_then(|(_, index)| *index);
                        let path = entry.path.clone();
                        self.paths.insert(path.clone(), (entry.modified, old));
                        requests.send(Request::Path(path)).ok();
                        old
                    }
                }
            } else {
                None
            };
            let index = own.or_else(|| {
                if entry.is_dir {
                    return self.directory;
                }
                if let Some(index) = self.types.get(&extension) {
                    return *index;
                }
                self.types.insert(extension.clone(), None);
                requests.send(Request::Type(extension)).ok();
                None
            })?;
            self.images.get(&index).cloned()
        }

        pub fn loaded(&mut self, loaded: Loaded) {
            let Loaded {
                request,
                index,
                png,
            } = loaded;
            if let Some(png) = png {
                // The new name doesn't exist in the gpui release the crates.io build uses.
                #[allow(deprecated)]
                let image = Image::from_bytes(ImageFormat::Png, png);
                self.images.insert(index, Arc::new(image));
            }
            match request {
                Request::Directory => self.directory = Some(index),
                Request::Type(extension) => {
                    self.types.insert(extension, Some(index));
                }
                Request::Path(path) => {
                    if let Some((_, known)) = self.paths.get_mut(&path) {
                        *known = Some(index);
                    }
                }
            }
        }
    }

    fn work(queue: &mpsc::Receiver<Request>, sender: &async_channel::Sender<Loaded>, size: i32) {
        // SAFETY: called once on this thread, which lives as long as the program.
        if let Err(error) = unsafe { OleInitialize(None) } {
            eprintln!("icon thread: {error}");
            return;
        }
        let list = match image_list(size) {
            Ok(list) => list,
            Err(error) => {
                eprintln!("icon thread: {error}");
                return;
            }
        };
        let mut sent = HashSet::new();
        let mut waiting = Vec::new();
        while let Ok(request) = queue.recv() {
            waiting.push(request);
            // The newest first: those rows are on the screen, older ones may be gone.
            while let Some(request) = {
                waiting.extend(queue.try_iter());
                waiting.pop()
            } {
                let Some(index) = icon_index(&request) else {
                    continue;
                };
                let png = if sent.insert(index) {
                    icon_png(&list, index)
                } else {
                    None
                };
                let loaded = Loaded {
                    request,
                    index,
                    png,
                };
                if sender.send_blocking(loaded).is_err() {
                    return;
                }
            }
        }
    }

    /// The smallest system image list that doesn't have to be scaled up.
    fn image_list(size: i32) -> windows::core::Result<IImageList> {
        for which in [SHIL_SMALL, SHIL_LARGE] {
            // SAFETY: plain calls with valid out pointers.
            unsafe {
                let list: IImageList = SHGetImageList(which as i32)?;
                let (mut width, mut height) = (0, 0);
                list.GetIconSize(&mut width, &mut height)?;
                if width >= size {
                    return Ok(list);
                }
            }
        }
        // SAFETY: as above.
        unsafe { SHGetImageList(SHIL_EXTRALARGE as i32) }
    }

    fn icon_index(request: &Request) -> Option<i32> {
        let wide = |text: &std::ffi::OsStr| -> Vec<u16> { text.encode_wide().chain([0]).collect() };
        let by_type = SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES;
        let (name, attributes, flags) = match request {
            Request::Directory => (wide("folder".as_ref()), FILE_ATTRIBUTE_DIRECTORY, by_type),
            Request::Type(extension) if extension.is_empty() => {
                (wide("file".as_ref()), FILE_ATTRIBUTE_NORMAL, by_type)
            }
            Request::Type(extension) => (
                wide(format!("file.{extension}").as_ref()),
                FILE_ATTRIBUTE_NORMAL,
                by_type,
            ),
            Request::Path(path) => (
                wide(path.as_os_str()),
                FILE_FLAGS_AND_ATTRIBUTES(0),
                SHGFI_SYSICONINDEX,
            ),
        };
        let mut info = SHFILEINFOW::default();
        // SAFETY: `name` is null-terminated and `info` has the size passed.
        let result = unsafe {
            SHGetFileInfoW(
                PCWSTR(name.as_ptr()),
                attributes,
                Some(&mut info),
                size_of::<SHFILEINFOW>() as u32,
                flags,
            )
        };
        (result != 0).then_some(info.iIcon)
    }

    struct Icon(HICON);

    impl Drop for Icon {
        fn drop(&mut self) {
            // SAFETY: owned by us and destroyed once.
            unsafe {
                let _ = DestroyIcon(self.0);
            }
        }
    }

    struct Bitmap(HBITMAP);

    impl Drop for Bitmap {
        fn drop(&mut self) {
            // SAFETY: owned by us and deleted once. Black and white icons have no color bitmap.
            unsafe {
                let _ = DeleteObject(self.0.into());
            }
        }
    }

    struct Dc(HDC);

    impl Drop for Dc {
        fn drop(&mut self) {
            // SAFETY: owned by us and deleted once.
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }

    fn icon_png(list: &IImageList, index: i32) -> Option<Vec<u8>> {
        // SAFETY: every handle is checked and owned by a guard before it is used.
        let (width, height, mut pixels, mask) = unsafe {
            let icon = Icon(list.GetIcon(index, ILD_TRANSPARENT.0).ok()?);
            let mut info = ICONINFO::default();
            GetIconInfo(icon.0, &mut info).ok()?;
            let (color, mask) = (Bitmap(info.hbmColor), Bitmap(info.hbmMask));
            let mut bitmap = BITMAP::default();
            let size = size_of::<BITMAP>() as i32;
            if GetObjectW(color.0.into(), size, Some((&raw mut bitmap).cast())) == 0 {
                return None;
            }
            let dc = Dc(CreateCompatibleDC(None));
            let (width, height) = (bitmap.bmWidth, bitmap.bmHeight);
            let pixels = read_bitmap(&dc, &color, width, height)?;
            let mask = read_bitmap(&dc, &mask, width, height)?;
            (width as u32, height as u32, pixels, mask)
        };
        // Icons from before Windows XP have no alpha, only the mask.
        let has_alpha = pixels.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0);
        let mask = mask.as_chunks::<4>().0;
        for (pixel, mask) in pixels.as_chunks_mut::<4>().0.iter_mut().zip(mask) {
            pixel.swap(0, 2);
            if !has_alpha {
                pixel[3] = if mask[0] == 0 { 255 } else { 0 };
            }
        }
        let image = image::RgbaImage::from_raw(width, height, pixels)?;
        let mut png = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .ok()?;
        Some(png)
    }

    /// BGRA, top row first.
    unsafe fn read_bitmap(dc: &Dc, bitmap: &Bitmap, width: i32, height: i32) -> Option<Vec<u8>> {
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0; (width * height * 4) as usize];
        // SAFETY: the buffer holds `height` rows of `width` 32-bit pixels, as `info` says.
        let rows = unsafe {
            GetDIBits(
                dc.0,
                bitmap.0,
                0,
                height as u32,
                Some(pixels.as_mut_ptr().cast()),
                &mut info,
                DIB_RGB_COLORS,
            )
        };
        (rows == height).then_some(pixels)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn programs_have_their_own_icon_and_unknown_types_share_one() {
            // SAFETY: once on this thread.
            unsafe { OleInitialize(None) }.unwrap();
            let windows = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
            let index = |request| icon_index(&request).unwrap();
            let own = index(Request::Path(windows.join("explorer.exe")));
            assert_ne!(own, index(Request::Type("exe".into())));
            assert_eq!(
                index(Request::Type("futae-unknown-1".into())),
                index(Request::Type("futae-unknown-2".into()))
            );
            let list = image_list(16).unwrap();
            let png = icon_png(&list, own).unwrap();
            let icon = image::load_from_memory(&png).unwrap().into_rgba8();
            assert!(icon.pixels().any(|pixel| pixel[3] == 255));
            assert!(icon.pixels().any(|pixel| pixel[3] == 0));
        }
    }
}
