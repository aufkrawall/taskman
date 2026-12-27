//! COM on the calling thread.

use std::cell::Cell;
use std::marker::PhantomData;

use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::core::{GUID, Interface, Result};

/// Give this thread an apartment for the rest of its life. A thread that has
/// one already keeps it, whatever its kind.
pub fn ensure(apartment: COINIT) {
    thread_local! {
        static READY: Cell<bool> = const { Cell::new(false) };
    }
    if !READY.replace(true) {
        // SAFETY: the reserved argument is absent. The apartment is never left,
        // so no interface can outlive it.
        let _ = unsafe { CoInitializeEx(None, apartment) };
    }
}

/// An apartment that the thread leaves again when this value goes.
pub struct Apartment {
    entered: bool,
    /// The apartment belongs to the thread that entered it.
    _thread: PhantomData<*const ()>,
}

impl Apartment {
    /// # Safety
    /// Every COM interface this thread obtains must be released before the
    /// value is dropped: leaving the apartment can unload the code behind it.
    pub unsafe fn enter(apartment: COINIT) -> Self {
        // SAFETY: the reserved argument is absent.
        let entered = unsafe { CoInitializeEx(None, apartment) }.is_ok();
        Self {
            entered,
            _thread: PhantomData,
        }
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.entered {
            // SAFETY: pairs with the successful call in `enter`, on the same
            // thread. Its caller has released all interfaces.
            unsafe { CoUninitialize() };
        }
    }
}

/// `CoCreateInstance` for a class that runs inside this process.
pub fn create<T: Interface>(class: &GUID) -> Result<T> {
    // SAFETY: the class is not aggregated, and `T` supplies the identifier of
    // the interface it stands for.
    unsafe { CoCreateInstance(class, None, CLSCTX_INPROC_SERVER) }
}
