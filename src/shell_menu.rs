use std::path::PathBuf;
use windows::{
    core::*,
    Win32::{
        Foundation::*,
        System::{Com::*, LibraryLoader::GetModuleHandleW},
        UI::{Shell::*, WindowsAndMessaging::*},
    },
};
thread_local! {static MENU:std::cell::RefCell<Option<IContextMenu>>=const{std::cell::RefCell::new(None)};}
unsafe extern "system" fn owner(h: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if matches!(
        msg,
        WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR
    ) {
        if let Some(ctx) = MENU.with(|x| x.borrow().clone()) {
            if let Ok(v) = ctx.cast::<IContextMenu3>() {
                let mut ret = LRESULT(0);
                if v.HandleMenuMsg2(msg, w, l, Some(&mut ret)).is_ok() {
                    return ret;
                }
            } else if let Ok(v) = ctx.cast::<IContextMenu2>() {
                if v.HandleMenuMsg(msg, w, l).is_ok() {
                    return LRESULT(0);
                }
            }
        }
    }
    DefWindowProcW(h, msg, w, l)
}
unsafe fn context(paths: &[PathBuf]) -> Result<IContextMenu> {
    struct Ids(Vec<*const Common::ITEMIDLIST>);
    impl Drop for Ids {
        fn drop(&mut self) {
            for p in &self.0 {
                unsafe { CoTaskMemFree(Some((*p).cast())) }
            }
        }
    }
    let mut ids = Ids(vec![]);
    for p in paths {
        if !p.is_absolute() {
            return Err(E_INVALIDARG.into());
        }
        let mut id = std::ptr::null_mut();
        SHParseDisplayName(&HSTRING::from(p.as_os_str()), None, &mut id, 0, None)?;
        ids.0.push(id);
    }
    let items = SHCreateShellItemArrayFromIDLists(&ids.0)?;
    items.BindToHandler(None, &BHID_SFUIObject)
}
unsafe fn show(paths: &[PathBuf]) -> Result<()> {
    let ctx = context(paths)?;
    let class = w!("RustExplorerMenuHost");
    let instance = GetModuleHandleW(None)?;
    RegisterClassW(&WNDCLASSW {
        lpfnWndProc: Some(owner),
        lpszClassName: class,
        hInstance: instance.into(),
        ..Default::default()
    });
    let mut pos = POINT::default();
    GetCursorPos(&mut pos)?;
    let hwnd = CreateWindowExW(
        WS_EX_TOOLWINDOW,
        class,
        None,
        WS_POPUP,
        pos.x,
        pos.y,
        1,
        1,
        None,
        None,
        instance,
        None,
    )?;
    let menu = CreatePopupMenu()?;
    MENU.with(|m| *m.borrow_mut() = Some(ctx.clone()));
    let result = (|| -> Result<()> {
        ctx.QueryContextMenu(menu, 0, 1, 0x6fff, CMF_NORMAL)?;
        let _ = SetForegroundWindow(hwnd);
        let n = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            pos.x,
            pos.y,
            0,
            hwnd,
            None,
        )
        .0;
        if n > 0 {
            ctx.InvokeCommand(&CMINVOKECOMMANDINFO {
                cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
                hwnd,
                fMask: 0x100,
                lpVerb: PCSTR((n - 1) as usize as *const u8),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            })?;
        }
        Ok(())
    })();
    MENU.with(|m| m.take());
    let _ = DestroyMenu(menu);
    let _ = DestroyWindow(hwnd);
    result
}
pub unsafe fn run() {
    let paths = std::env::args_os()
        .skip(2)
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    if paths.is_empty() || CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
        return;
    }
    if show(&paths).is_err() {
        MessageBoxW(
            None,
            w!("Меню Windows недоступно для выбранных объектов"),
            w!("Rust Explorer"),
            MB_OK,
        );
    }
    CoUninitialize();
}
#[test]
#[ignore]
fn isolated_menu_query() {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let c = context(&[p]).unwrap();
        let menu = CreatePopupMenu().unwrap();
        c.QueryContextMenu(menu, 0, 1, 0x6fff, CMF_NORMAL).unwrap();
        assert!(GetMenuItemCount(menu) > 0);
        DestroyMenu(menu).unwrap();
        drop(c);
        CoUninitialize();
    }
}
