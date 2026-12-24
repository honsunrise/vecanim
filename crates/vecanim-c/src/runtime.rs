#[cfg(all(feature = "c-allocator", not(feature = "std")))]
mod c_alloc {
    use core::alloc::{GlobalAlloc, Layout};
    use core::ffi::c_void;
    use core::ptr;

    unsafe extern "C" {
        fn malloc(size: usize) -> *mut c_void;
        fn free(ptr: *mut c_void);
    }

    pub struct CMallocAllocator;

    unsafe impl GlobalAlloc for CMallocAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let align = layout.align().max(core::mem::size_of::<usize>());
            let header = core::mem::size_of::<usize>();
            let Some(total) = layout
                .size()
                .checked_add(align)
                .and_then(|n| n.checked_add(header))
            else {
                return ptr::null_mut();
            };
            let raw = unsafe { malloc(total) } as usize;
            if raw == 0 {
                return ptr::null_mut();
            }
            let aligned = (raw + header + align - 1) & !(align - 1);
            let slot = (aligned - header) as *mut usize;
            unsafe {
                ptr::write(slot, raw);
            }
            aligned as *mut u8
        }

        unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
            if ptr.is_null() {
                return;
            }
            let header = core::mem::size_of::<usize>();
            let slot = (ptr as usize - header) as *const usize;
            let raw = unsafe { ptr::read(slot) } as *mut c_void;
            unsafe {
                free(raw);
            }
        }
    }

    #[global_allocator]
    static GLOBAL_C_ALLOC: CMallocAllocator = CMallocAllocator;
}

#[cfg(all(feature = "c-panic", not(feature = "std"), not(test)))]
mod c_panic_impl {
    use core::panic::PanicInfo;

    unsafe extern "C" {
        fn abort() -> !;
    }

    #[panic_handler]
    fn panic(_info: &PanicInfo<'_>) -> ! {
        unsafe { abort() }
    }

    #[cfg(not(target_os = "none"))]
    #[unsafe(no_mangle)]
    extern "C" fn rust_eh_personality() {}
}
