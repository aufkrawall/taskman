//! A premultiplied software swap chain attached to a `DirectComposition` visual.

use super::{Com, GUID, HRESULT, HWND, SwapChainDescription, c_void, check, mem, ptr};

type CreateDevice =
    unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT;

fn create_device() -> Result<CreateDevice, String> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    static CREATE: std::sync::OnceLock<Result<CreateDevice, String>> = std::sync::OnceLock::new();
    CREATE
        .get_or_init(|| {
            // SAFETY: load the Windows copy once and retain it while any visual may exist.
            let module = unsafe {
                LoadLibraryExW(
                    windows_sys::w!("dcomp.dll"),
                    ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            };
            if module.is_null() {
                return Err(std::io::Error::last_os_error().to_string());
            }
            // SAFETY: this is the documented signature of the function exported from dcomp.dll.
            unsafe {
                GetProcAddress(module, windows_sys::s!("DCompositionCreateDevice")).map(|f| {
                    mem::transmute::<unsafe extern "system" fn() -> isize, CreateDevice>(f)
                })
            }
            .ok_or_else(|| "dcomp.dll has no DCompositionCreateDevice".to_owned())
        })
        .clone()
}

pub(super) struct Visual {
    _target: Com,
    _root: Com,
    _device: Com,
}

pub(super) fn attach(
    window: HWND,
    factory: &Com,
    device: &Com,
    dxgi: &Com,
    description: &SwapChainDescription,
) -> Result<(Com, Visual), String> {
    let chain = factory.get("CreateSwapChainForComposition", |this, out| {
        // SAFETY: slot 24 is IDXGIFactory2::CreateSwapChainForComposition; all inputs live for the call.
        unsafe {
            let create: unsafe extern "system" fn(
                *mut c_void,
                *mut c_void,
                *const SwapChainDescription,
                *mut c_void,
                *mut *mut c_void,
            ) -> HRESULT = mem::transmute(factory.function(24));
            create(this, device.0.as_ptr(), description, ptr::null_mut(), out)
        }
    })?;
    let create_device = create_device()?;
    let composition = dxgi.get("DCompositionCreateDevice", |this, out| {
        const DEVICE: GUID = GUID::from_u128(0xc37ea93a_e7aa_450d_b16f_9746cb0407f3);
        // SAFETY: this is IDXGIDevice and the requested interface is IDCompositionDevice.
        unsafe { create_device(this, &DEVICE, out) }
    })?;
    let target = composition.get("CreateTargetForHwnd", |this, out| {
        // SAFETY: IDCompositionDevice slot 6; the caller owns the window.
        unsafe {
            let create: unsafe extern "system" fn(
                *mut c_void,
                HWND,
                i32,
                *mut *mut c_void,
            ) -> HRESULT = mem::transmute(composition.function(6));
            create(this, window, 1, out)
        }
    })?;
    let root = composition.get("CreateVisual", |this, out| {
        // SAFETY: IDCompositionDevice slot 7 creates an IDCompositionVisual.
        unsafe {
            let create: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
                mem::transmute(composition.function(7));
            create(this, out)
        }
    })?;
    type SetObject = unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT;
    // SAFETY: SetContent takes the swap chain, SetRoot its visual; all objects stay alive until after Commit.
    unsafe {
        let content: SetObject = mem::transmute(root.function(15));
        check("SetContent", content(root.0.as_ptr(), chain.0.as_ptr()))?;
        let set_root: SetObject = mem::transmute(target.function(3));
        check("SetRoot", set_root(target.0.as_ptr(), root.0.as_ptr()))?;
        let commit: unsafe extern "system" fn(*mut c_void) -> HRESULT =
            mem::transmute(composition.function(3));
        check("Commit", commit(composition.0.as_ptr()))?;
    }
    Ok((
        chain,
        Visual {
            _target: target,
            _root: root,
            _device: composition,
        },
    ))
}
