//! The Explorer context menu.
//!
//! It runs on its own STA thread with its own owner window. `TrackPopupMenuEx` spins a modal
//! message loop and shell extensions run arbitrary code, and neither may happen on gpui's thread.

use std::{cell::RefCell, path::PathBuf, sync::mpsc};

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
        System::{
            Com::{CoTaskMemFree, IBindCtx},
            LibraryLoader::GetModuleHandleW,
            Ole::OleInitialize,
        },
        UI::{
            Shell::{
                BHID_SFUIObject, CMF_EXTENDEDVERBS, CMF_NORMAL, CMIC_MASK_PTINVOKE,
                CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, Common::ITEMIDLIST, IContextMenu,
                IContextMenu2, IContextMenu3, SHCreateShellItemArrayFromIDLists,
                SHParseDisplayName,
            },
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, Interface, PCSTR, PCWSTR, w},
};

const WM_SHOW_MENU: u32 = WM_APP + 1;
const FIRST_ID: u32 = 1;

pub struct Request {
    pub paths: Vec<PathBuf>,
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
    pub fn start() -> Option<Self> {
        let (sender, receiver) = mpsc::channel();
        std::thread::Builder::new()
            .name("shell-menu".into())
            .spawn(move || {
                // SAFETY: the window is created and pumped on this thread only.
                if let Err(error) = unsafe { run(sender) } {
                    eprintln!("shell menu thread: {error}");
                }
            })
            .ok()?;
        receiver.recv().ok().map(|hwnd| Self { hwnd })
    }

    pub fn show(&self, request: Request) {
        let request = Box::into_raw(Box::new(request));
        // SAFETY: on success the window procedure takes ownership of `request`; on failure the
        // message was never queued, so it is reclaimed here.
        unsafe {
            if PostMessageW(
                Some(HWND(self.hwnd as _)),
                WM_SHOW_MENU,
                WPARAM(0),
                LPARAM(request as isize),
            )
            .is_err()
            {
                drop(Box::from_raw(request));
            }
        }
    }
}

thread_local! {
    /// The menu being tracked. Its owner-drawn items and lazy submenus need our window messages.
    static ACTIVE: RefCell<Option<IContextMenu>> = const { RefCell::new(None) };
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

struct Menu(HMENU);

impl Drop for Menu {
    fn drop(&mut self) {
        // SAFETY: created by `CreatePopupMenu` and destroyed once.
        unsafe {
            let _ = DestroyMenu(self.0);
        }
    }
}

unsafe fn show(hwnd: HWND, request: &Request) -> windows::core::Result<()> {
    unsafe {
        let ids = request
            .paths
            .iter()
            .map(|path| {
                let mut id = std::ptr::null_mut();
                SHParseDisplayName(
                    &HSTRING::from(path.as_path()),
                    None::<&IBindCtx>,
                    &mut id,
                    0,
                    None,
                )?;
                Ok(IdList(id))
            })
            .collect::<windows::core::Result<Vec<_>>>()?;
        let raw: Vec<*const ITEMIDLIST> = ids.iter().map(|id| id.0 as *const _).collect();
        let items = SHCreateShellItemArrayFromIDLists(&raw)?;
        let context: IContextMenu = items.BindToHandler(None::<&IBindCtx>, &BHID_SFUIObject)?;

        let menu = Menu(CreatePopupMenu()?);
        let flags = if request.extended {
            CMF_NORMAL | CMF_EXTENDEDVERBS
        } else {
            CMF_NORMAL
        };
        context
            .QueryContextMenu(menu.0, 0, FIRST_ID, 0x7FFF, flags)
            .ok()?;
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

        if let Some(offset) = (picked.0 as u32).checked_sub(FIRST_ID) {
            let info = CMINVOKECOMMANDINFOEX {
                cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                fMask: CMIC_MASK_PTINVOKE,
                hwnd,
                lpVerb: PCSTR(offset as usize as *const u8),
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
