//! Native shell drag source and drop routing. Never retain a borrow of the
//! window state while OLE runs its nested message loop.
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    time::Instant,
};
use windows::core::{implement, Result, HSTRING};
use windows::Win32::{
    Foundation::{E_INVALIDARG, HWND, POINTL},
    System::{
        Com::{CoTaskMemFree, IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL},
        Ole::*,
        SystemServices::{MK_CONTROL, MK_SHIFT, MODIFIERKEYS_FLAGS},
    },
    UI::Shell::*,
};

#[derive(Clone, Debug, PartialEq)]
pub enum Destination {
    Folder(PathBuf, Option<usize>),
    Tab(usize, PathBuf),
    Favorites,
}

struct Id(*mut Common::ITEMIDLIST);
impl Drop for Id {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0.cast())) }
    }
}
fn shell_data(paths: &[PathBuf]) -> Result<IDataObject> {
    if paths.is_empty() {
        return Err(E_INVALIDARG.into());
    }
    let mut ids = Vec::with_capacity(paths.len());
    for path in paths {
        let mut id = Id(std::ptr::null_mut());
        unsafe {
            SHParseDisplayName(&HSTRING::from(path.as_os_str()), None, &mut id.0, 0, None)?;
        }
        ids.push(id);
    }
    let raw: Vec<_> = ids.iter().map(|id| id.0.cast_const()).collect();
    unsafe { SHCreateShellItemArrayFromIDLists(&raw)?.BindToHandler(None, &BHID_DataObject) }
}
thread_local! {static LOCAL:RefCell<Vec<PathBuf>>=const{RefCell::new(Vec::new())};}
pub fn start(hwnd: HWND, paths: &[PathBuf]) -> Result<()> {
    let data = shell_data(paths)?;
    // The shell expands short (8.3) names. Compare the same OLE representation
    // on both sides, including multi-select and non-ASCII names.
    let offered = read_paths(&data)?;
    LOCAL.with(|s| s.replace(offered));
    let result = unsafe { SHDoDragDrop(hwnd, &data, None, DROPEFFECT_COPY | DROPEFFECT_MOVE) };
    LOCAL.take();
    result?;
    Ok(())
}

pub struct Registration(HWND);
impl Registration {
    pub fn install(hwnd: HWND) -> Result<Self> {
        unsafe {
            OleInitialize(None)?;
            let t: IDropTarget = Receiver {
                hwnd,
                valid: Cell::new(false),
                hover: RefCell::new(None),
            }
            .into();
            if let Err(e) = RegisterDragDrop(hwnd, &t) {
                OleUninitialize();
                return Err(e);
            }
        }
        Ok(Self(hwnd))
    }
}
impl Drop for Registration {
    fn drop(&mut self) {
        unsafe {
            let _ = RevokeDragDrop(self.0);
            OleUninitialize();
        }
    }
}

fn files(data: &IDataObject) -> bool {
    let fmt = FORMATETC {
        cfFormat: CF_HDROP.0,
        dwAspect: DVASPECT_CONTENT.0,
        tymed: TYMED_HGLOBAL.0 as u32,
        ..Default::default()
    };
    let fmt = FORMATETC { lindex: -1, ..fmt };
    unsafe { data.QueryGetData(&fmt).is_ok() }
}

fn effect(keys: MODIFIERKEYS_FLAGS, allowed: DROPEFFECT, pin: bool) -> DROPEFFECT {
    let requested = if !pin && keys.contains(MK_SHIFT) && !keys.contains(MK_CONTROL) {
        DROPEFFECT_MOVE
    } else {
        DROPEFFECT_COPY
    };
    allowed & requested
}
fn read_paths(data: &IDataObject) -> Result<Vec<PathBuf>> {
    use std::os::windows::ffi::OsStringExt;
    unsafe {
        let fmt = FORMATETC {
            cfFormat: CF_HDROP.0,
            dwAspect: DVASPECT_CONTENT.0,
            tymed: TYMED_HGLOBAL.0 as u32,
            lindex: -1,
            ..Default::default()
        };
        let mut medium = data.GetData(&fmt)?;
        let mut list = Vec::new();
        if medium.tymed == TYMED_HGLOBAL.0 as u32 && !medium.u.hGlobal.0.is_null() {
            let h = HDROP(medium.u.hGlobal.0);
            let count = DragQueryFileW(h, u32::MAX, None);
            for i in 0..count {
                let len = DragQueryFileW(h, i, None);
                if len == 0 || len > 32767 {
                    list.clear();
                    break;
                }
                let mut buf = vec![0u16; len as usize + 1];
                if DragQueryFileW(h, i, Some(&mut buf)) != len {
                    list.clear();
                    break;
                }
                buf.pop();
                let path = PathBuf::from(std::ffi::OsString::from_wide(&buf));
                if !path.is_absolute() {
                    list.clear();
                    break;
                }
                list.push(path);
            }
        }
        ReleaseStgMedium(&mut medium);
        if list.is_empty() {
            return Err(E_INVALIDARG.into());
        }
        Ok(list)
    }
}
#[implement(IDropTarget)]
struct Receiver {
    hwnd: HWND,
    valid: Cell<bool>,
    hover: RefCell<Option<(Destination, Instant)>>,
}
impl Receiver_Impl {
    fn route(
        &self,
        keys: MODIFIERKEYS_FLAGS,
        pt: POINTL,
        out: *mut DROPEFFECT,
        allow_hover: bool,
    ) -> Option<Destination> {
        let effect_out = unsafe { out.as_mut() }?;
        let allowed = *effect_out;
        *effect_out = DROPEFFECT_NONE;
        if !self.valid.get() {
            return None;
        }
        let Some(dest) = crate::window::drop_site(self.hwnd, pt) else {
            self.hover.take();
            return None;
        };
        let wanted = effect(keys, allowed, dest == Destination::Favorites);
        // Only a local, verified source may move files asynchronously. Never tell
        // another application to delete originals before our transfer completes.
        if wanted == DROPEFFECT_MOVE && LOCAL.with(|s| s.borrow().is_empty()) {
            return None;
        }
        if wanted == DROPEFFECT_NONE {
            return None;
        }
        if allow_hover {
            let open = {
                let mut hover = self.hover.borrow_mut();
                match &*hover {
                    Some((prev, since)) if prev == &dest => since.elapsed().as_millis() >= 850,
                    _ => {
                        *hover = Some((dest.clone(), Instant::now()));
                        false
                    }
                }
            };
            if open {
                self.hover.take();
                crate::window::spring_open(self.hwnd, &dest);
            }
        }
        *effect_out = wanted;
        Some(dest)
    }
}
impl IDropTarget_Impl for Receiver_Impl {
    fn DragEnter(
        &self,
        data: Option<&IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        out: *mut DROPEFFECT,
    ) -> Result<()> {
        self.hover.take();
        self.valid.set(data.is_some_and(files));
        self.route(keys, *pt, out, true);
        Ok(())
    }
    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, out: *mut DROPEFFECT) -> Result<()> {
        self.route(keys, *pt, out, true);
        Ok(())
    }
    fn DragLeave(&self) -> Result<()> {
        self.hover.take();
        self.valid.set(false);
        Ok(())
    }
    fn Drop(
        &self,
        data: Option<&IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        out: *mut DROPEFFECT,
    ) -> Result<()> {
        let dest = self.route(keys, *pt, out, false);
        self.DragLeave()?;
        let output = unsafe { out.as_mut() }.ok_or(E_INVALIDARG)?;
        let wanted = std::mem::replace(output, DROPEFFECT_NONE);
        let (Some(dest), Some(data)) = (dest, data) else {
            return Ok(());
        };
        if !files(data) {
            return Ok(());
        }
        let paths = read_paths(data)?;
        let result = match dest {
            Destination::Favorites => {
                if paths.len() <= 64 && paths.iter().all(|p| p.is_dir()) {
                    crate::window::pin_folders(self.hwnd, paths)
                } else {
                    Err(E_INVALIDARG.into())
                }
            }
            Destination::Folder(path, _) | Destination::Tab(_, path) => {
                if wanted == DROPEFFECT_MOVE && !LOCAL.with(|s| *s.borrow() == paths) {
                    return Err(E_INVALIDARG.into());
                }
                crate::window::receive_files(self.hwnd, paths, path, wanted)
            }
        };
        match result {
            Ok(done) => {
                *output = done;
            }
            Err(_) => crate::window::after_drop(self.hwnd, true),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drop_effects_respect_source_limits() {
        let both = DROPEFFECT_MOVE | DROPEFFECT_COPY;
        assert_eq!(effect(MODIFIERKEYS_FLAGS(0), both, false), DROPEFFECT_COPY);
        assert_eq!(effect(MK_SHIFT, both, false), DROPEFFECT_MOVE);
        assert_eq!(effect(MK_CONTROL, both, false), DROPEFFECT_COPY);
        assert_eq!(effect(MK_SHIFT, DROPEFFECT_COPY, false), DROPEFFECT_NONE);
        assert_eq!(effect(MK_SHIFT, both, true), DROPEFFECT_COPY);
    }
    #[test]
    fn shell_file_transfer_in_temporary_folders() {
        use std::fs;
        let dir = std::env::temp_dir().join(format!(
            "explorer-drop-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let dest = dir.join("dest");
        fs::create_dir(&dest).unwrap();
        unsafe {
            OleInitialize(None).unwrap();
        }
        for (keys, wanted, name) in [
            (MK_CONTROL, DROPEFFECT_COPY, "копия.txt"),
            (MK_SHIFT, DROPEFFECT_MOVE, "move.txt"),
        ] {
            let path = dir.join(name);
            fs::write(&path, b"drag test").unwrap();
            let data = shell_data(std::slice::from_ref(&path)).unwrap();
            assert!(files(&data));
            let _ = keys;
            let got = read_paths(&data).unwrap();
            assert_eq!(got.len(), 1);
            assert_eq!(fs::canonicalize(&got[0]).unwrap(), fs::canonicalize(&path).unwrap());
            let result = crate::ops::copy_or_move_paths_with_progress(
                &got,
                &dest,
                wanted == DROPEFFECT_MOVE,
                None,
            );
            assert_eq!(result.completed, 1);
            let done = wanted;
            for _ in 0..100 {
                if dest.join(name).exists() && (wanted == DROPEFFECT_COPY || !path.exists()) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            assert_eq!(
                fs::read(dest.join(name)).unwrap(),
                b"drag test",
                "effect {done:?}"
            );
            assert_eq!(path.exists(), wanted == DROPEFFECT_COPY);
        }
        let group: Vec<_> = (1..=5).map(|i| {
            let path = dir.join(format!("серия-{i}.mkv"));
            fs::write(&path, [i]).unwrap();
            path
        }).collect();
        let data = shell_data(&group).unwrap();
        let got = read_paths(&data).unwrap();
        assert_eq!(got.len(), 5);
        let result = crate::ops::copy_or_move_paths_with_progress(&got, &dest, false, None);
        assert_eq!(result.completed, 5, "{:?}", result.first_error);
        for path in group {
            assert_eq!(fs::read(dest.join(path.file_name().unwrap())).unwrap(), fs::read(path).unwrap());
        }
        unsafe {
            OleUninitialize();
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
