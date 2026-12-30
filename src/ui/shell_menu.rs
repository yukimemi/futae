//! The Explorer context menu.
//!
//! It runs on its own STA thread with its own owner window. `TrackPopupMenuEx` spins a modal
//! message loop and shell extensions run arbitrary code, and neither may happen on gpui's thread.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    sync::mpsc,
};

use windows::{
    Win32::{
        Foundation::{HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM},
        System::{
            Com::{CoTaskMemFree, IBindCtx},
            DataExchange::IsClipboardFormatAvailable,
            LibraryLoader::GetModuleHandleW,
            Ole::{CF_HDROP, OleInitialize},
        },
        UI::{
            Shell::{
                BHID_SFUIObject, CMF_EXTENDEDVERBS, CMF_NORMAL, CMIC_MASK_PTINVOKE,
                CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, Common::ITEMIDLIST, GCS_VERBW,
                IContextMenu, IContextMenu2, IContextMenu3, IShellFolder, SEE_MASK_UNICODE,
                SHBindToObject, SHCNE_ALLEVENTS, SHCNRF_NewDelivery, SHCNRF_ShellLevel,
                SHChangeNotification_Lock, SHChangeNotification_Unlock, SHChangeNotifyDeregister,
                SHChangeNotifyEntry, SHChangeNotifyRegister, SHCreateShellItemArrayFromIDLists,
                SHParseDisplayName,
            },
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, Interface, PCSTR, PCWSTR, PSTR, s, w},
};

const WM_SHOW_MENU: u32 = WM_APP + 1;
const WM_SHELL_CHANGE: u32 = WM_APP + 2;
const WM_WATCH_PANES: u32 = WM_APP + 3;
const FIRST_ID: u32 = 1;
const LAST_ID: u32 = 0x7FFF;
const PASTE_ID: u32 = LAST_ID + 1;

pub enum Target {
    Items(Vec<PathBuf>),
    /// The directory itself, as on the empty space of an Explorer window: New, Paste and so on.
    Folder(PathBuf),
}

pub struct Request {
    pub target: Target,
    /// Screen position in physical pixels, or `None` for the mouse pointer.
    pub at: Option<(i32, i32)>,
    pub extended: bool,
    /// The window that gets the focus back.
    pub return_to: isize,
}

pub struct ShellMenu {
    hwnd: isize,
}

impl ShellMenu {
    /// The receiver hears about it when Explorer changes the directory a menu was opened in,
    /// since commands such as Paste go on after the menu has closed.
    pub fn start() -> Option<(Self, async_channel::Receiver<()>)> {
        let (sender, receiver) = mpsc::channel();
        let (changed, changes) = async_channel::bounded(1);
        std::thread::Builder::new()
            .name("shell-menu".into())
            .spawn(move || {
                CHANGED.set(Some(changed));
                // SAFETY: the window is created and pumped on this thread only.
                if let Err(error) = unsafe { run(sender) } {
                    eprintln!("shell menu thread: {error}");
                }
            })
            .ok()?;
        let hwnd = receiver.recv().ok()?;
        Some((Self { hwnd }, changes))
    }

    pub fn show(&self, request: Request) {
        self.post(WM_SHOW_MENU, request);
    }

    pub(super) fn watch_panes(&self, dirs: [&Path; 2]) {
        self.post(WM_WATCH_PANES, dirs.map(Path::to_path_buf));
    }

    fn post<T>(&self, message: u32, payload: T) {
        let payload = Box::into_raw(Box::new(payload));
        // SAFETY: the message identifies the payload type. On success the window procedure takes
        // ownership; on failure the message was never queued, so it is reclaimed here.
        unsafe {
            if PostMessageW(
                Some(HWND(self.hwnd as _)),
                message,
                WPARAM(0),
                LPARAM(payload as isize),
            )
            .is_err()
            {
                drop(Box::from_raw(payload));
            }
        }
    }
}

thread_local! {
    /// The menu being tracked. Its owner-drawn items and lazy submenus need our window messages.
    static ACTIVE: RefCell<Option<IContextMenu>> = const { RefCell::new(None) };
    static CHANGED: RefCell<Option<async_channel::Sender<()>>> = const { RefCell::new(None) };
    static WATCHES: RefCell<Vec<(PathBuf, u32)>> = const { RefCell::new(Vec::new()) };
}

unsafe fn run(sender: mpsc::Sender<isize>) -> windows::core::Result<()> {
    unsafe {
        OleInitialize(None)?;
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            lpszClassName: w!("FutaeShellMenu"),
            ..Default::default()
        };
        RegisterClassW(&class);
        // Not a message-only window: those can't become the foreground window, and without that
        // the menu doesn't close on an outside click.
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class.lpszClassName,
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        sender.send(hwnd.0 as isize).ok();

        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        Ok(())
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match message {
            WM_SHOW_MENU => {
                let request = Box::from_raw(lparam.0 as *mut Request);
                // A second request can only arrive from inside the first one's modal loop.
                if ACTIVE.with_borrow(Option::is_none) {
                    if let Err(error) = show(hwnd, &request) {
                        eprintln!("context menu: {error}");
                    }
                    ACTIVE.set(None);
                    // Give the focus back unless the command opened a window of its own. This has
                    // to come before hiding, which makes Windows pick another foreground window.
                    if GetForegroundWindow() == hwnd {
                        let _ = SetForegroundWindow(HWND(request.return_to as _));
                    }
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                LRESULT(0)
            }
            WM_WATCH_PANES => {
                let dirs = Box::from_raw(lparam.0 as *mut [PathBuf; 2]);
                watch_panes(hwnd, *dirs);
                LRESULT(0)
            }
            WM_SHELL_CHANGE => {
                // What changed doesn't matter, but the notification has to be freed.
                let lock =
                    SHChangeNotification_Lock(HANDLE(wparam.0 as _), lparam.0 as u32, None, None);
                let _ = SHChangeNotification_Unlock(lock);
                CHANGED.with_borrow(|changed| {
                    if let Some(changed) = changed {
                        // Full means a reload is due already.
                        let _ = changed.try_send(());
                    }
                });
                LRESULT(0)
            }
            WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR => {
                // Cloned out of the cell: the handler can re-enter this procedure.
                let menu = ACTIVE.with_borrow(Clone::clone);
                if let Some(menu) = &menu {
                    if let Ok(menu) = menu.cast::<IContextMenu3>() {
                        let mut result = LRESULT(0);
                        if menu
                            .HandleMenuMsg2(message, wparam, lparam, Some(&mut result))
                            .is_ok()
                        {
                            return if message == WM_MENUCHAR {
                                result
                            } else {
                                LRESULT(1)
                            };
                        }
                    } else if let Ok(menu) = menu.cast::<IContextMenu2>()
                        && menu.HandleMenuMsg(message, wparam, lparam).is_ok()
                    {
                        return LRESULT(0);
                    }
                }
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
            _ => DefWindowProcW(hwnd, message, wparam, lparam),
        }
    }
}

struct IdList(*mut ITEMIDLIST);

impl Drop for IdList {
    fn drop(&mut self) {
        // SAFETY: allocated by `SHParseDisplayName` and freed once.
        unsafe { CoTaskMemFree(Some(self.0 as _)) }
    }
}

fn parse(path: &Path) -> windows::core::Result<IdList> {
    let mut id = std::ptr::null_mut();
    // SAFETY: the returned list is owned by `IdList`.
    unsafe {
        SHParseDisplayName(&HSTRING::from(path), None::<&IBindCtx>, &mut id, 0, None)?;
    }
    Ok(IdList(id))
}

struct Menu(HMENU);

impl Drop for Menu {
    fn drop(&mut self) {
        // SAFETY: created by `CreatePopupMenu` and destroyed once.
        unsafe {
            let _ = DestroyMenu(self.0);
        }
    }
}

/// Keep each displayed directory subscribed independently: a Paste can outlive its menu.
unsafe fn watch_panes(hwnd: HWND, dirs: [PathBuf; 2]) {
    WATCHES.with_borrow_mut(|watches| {
        watches.retain(|(dir, registration)| {
            let keep = dirs.contains(dir);
            if !keep {
                let _ = unsafe { SHChangeNotifyDeregister(*registration) };
            }
            keep
        });
    });

    for dir in dirs {
        if WATCHES.with_borrow(|watches| watches.iter().any(|(path, _)| *path == dir)) {
            continue;
        }
        // Shell subscriptions hold no directory handle that would keep its parents from being
        // renamed. Register each PIDL separately as required by SHChangeNotifyRegister.
        let id = match parse(&dir) {
            Ok(id) => id,
            Err(error) => {
                eprintln!("shell menu watch: {error}");
                continue;
            }
        };
        let entry = SHChangeNotifyEntry {
            pidl: id.0,
            fRecursive: false.into(),
        };
        let registration = unsafe {
            SHChangeNotifyRegister(
                hwnd,
                SHCNRF_ShellLevel | SHCNRF_NewDelivery,
                SHCNE_ALLEVENTS.0 as i32,
                WM_SHELL_CHANGE,
                1,
                &entry,
            )
        };
        if registration != 0 {
            WATCHES.with_borrow_mut(|watches| watches.push((dir, registration)));
        }
    }
}

unsafe fn items_menu(paths: &[PathBuf]) -> windows::core::Result<IContextMenu> {
    let ids = paths
        .iter()
        .map(|path| parse(path))
        .collect::<windows::core::Result<Vec<_>>>()?;
    let raw: Vec<*const ITEMIDLIST> = ids.iter().map(|id| id.0 as *const _).collect();
    unsafe {
        SHCreateShellItemArrayFromIDLists(&raw)?.BindToHandler(None::<&IBindCtx>, &BHID_SFUIObject)
    }
}

/// Explorer's window adds Paste to a folder's menu itself, so the menu may come without it.
unsafe fn add_paste(menu: HMENU, context: &IContextMenu) -> windows::core::Result<()> {
    unsafe {
        for index in 0..GetMenuItemCount(Some(menu)) {
            // Submenus and separators have no command.
            let Some(offset) = GetMenuItemID(menu, index)
                .checked_sub(FIRST_ID)
                .filter(|offset| *offset <= LAST_ID - FIRST_ID)
            else {
                continue;
            };
            let mut verb = [0u16; 64];
            let found = context.GetCommandString(
                offset as usize,
                GCS_VERBW,
                None,
                PSTR(verb.as_mut_ptr().cast()),
                verb.len() as u32,
            );
            if found.is_ok() && verb.starts_with(&"paste\0".encode_utf16().collect::<Vec<_>>()) {
                return Ok(());
            }
        }
        let state = if IsClipboardFormatAvailable(CF_HDROP.0.into()).is_ok() {
            MF_ENABLED
        } else {
            MF_GRAYED
        };
        InsertMenuW(
            menu,
            0,
            MF_BYPOSITION | MF_STRING | state,
            PASTE_ID as usize,
            w!("&Paste"),
        )?;
        InsertMenuW(menu, 1, MF_BYPOSITION | MF_SEPARATOR, 0, PCWSTR::null())
    }
}

/// Runs the Paste that Explorer has on a folder as an item.
unsafe fn paste_into(hwnd: HWND, folder: &Path) -> windows::core::Result<()> {
    unsafe {
        let context = items_menu(&[folder.to_path_buf()])?;
        // Verbs are only known once the menu has been filled.
        let menu = Menu(CreatePopupMenu()?);
        context
            .QueryContextMenu(menu.0, 0, FIRST_ID, LAST_ID, CMF_NORMAL)
            .ok()?;
        let info = CMINVOKECOMMANDINFO {
            cbSize: size_of::<CMINVOKECOMMANDINFO>() as u32,
            hwnd,
            lpVerb: s!("paste"),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        context.InvokeCommand(&info)
    }
}

unsafe fn show(hwnd: HWND, request: &Request) -> windows::core::Result<()> {
    unsafe {
        let context: IContextMenu = match &request.target {
            Target::Items(paths) => items_menu(paths)?,
            Target::Folder(path) => {
                let id = parse(path)?;
                let folder: IShellFolder =
                    SHBindToObject(None::<&IShellFolder>, id.0, None::<&IBindCtx>)?;
                folder.CreateViewObject(hwnd)?
            }
        };

        let menu = Menu(CreatePopupMenu()?);
        let flags = if request.extended {
            CMF_NORMAL | CMF_EXTENDEDVERBS
        } else {
            CMF_NORMAL
        };
        context
            .QueryContextMenu(menu.0, 0, FIRST_ID, LAST_ID, flags)
            .ok()?;
        if let Target::Folder(_) = request.target {
            add_paste(menu.0, &context)?;
        }
        ACTIVE.set(Some(context.clone()));

        let mut at = POINT::default();
        match request.at {
            Some((x, y)) => at = POINT { x, y },
            None => GetCursorPos(&mut at)?,
        }
        // Dialogs opened by a command center on their owner.
        SetWindowPos(
            hwnd,
            None,
            at.x,
            at.y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )?;
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetForegroundWindow(hwnd);
        let picked = TrackPopupMenuEx(
            menu.0,
            (TPM_RETURNCMD | TPM_RIGHTBUTTON).0,
            at.x,
            at.y,
            hwnd,
            None,
        );
        // Documented workaround so the next menu doesn't close at once.
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));

        let picked = picked.0 as u32;
        if picked == PASTE_ID
            && let Target::Folder(path) = &request.target
        {
            paste_into(hwnd, path)?;
        } else if let Some(offset) = picked.checked_sub(FIRST_ID) {
            // Commands on a folder, such as a terminal, start in it.
            let directory = match &request.target {
                Target::Items(_) => None,
                Target::Folder(path) => Some(HSTRING::from(path.as_path())),
            };
            let info = CMINVOKECOMMANDINFOEX {
                cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                fMask: CMIC_MASK_PTINVOKE | SEE_MASK_UNICODE,
                hwnd,
                lpVerb: PCSTR(offset as usize as *const u8),
                lpVerbW: PCWSTR(offset as usize as *const u16),
                lpDirectoryW: directory
                    .as_ref()
                    .map_or(PCWSTR::null(), |path| PCWSTR(path.as_ptr())),
                nShow: SW_SHOWNORMAL.0,
                ptInvoke: at,
                ..Default::default()
            };
            context.InvokeCommand(&info as *const _ as *const CMINVOKECOMMANDINFO)?;
        }
        Ok(())
    }
}

pub fn hwnd(window: &gpui::Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
        _ => None,
    }
}

pub fn to_screen(hwnd: isize, x: gpui::Pixels, y: gpui::Pixels, scale: f32) -> (i32, i32) {
    let mut point = POINT {
        x: (f32::from(x) * scale) as i32,
        y: (f32::from(y) * scale) as i32,
    };
    // SAFETY: only converts coordinates; a stale handle makes it fail and leave `point` as is.
    let _ = unsafe { windows::Win32::Graphics::Gdi::ClientToScreen(HWND(hwnd as _), &mut point) };
    (point.x, point.y)
}
