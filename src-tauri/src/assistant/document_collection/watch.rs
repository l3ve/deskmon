use super::CollectionRoot;
use std::{
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};

const MAX_DIRTY_PATHS: usize = 512;
const IDLE: Duration = Duration::from_millis(250);
const DEBOUNCE: Duration = Duration::from_millis(150);

pub(super) enum Batch {
    Paths(Vec<PathBuf>),
    Full,
    Restart,
}

impl Batch {
    fn add(&mut self, path: &Path) {
        let Self::Paths(paths) = self else { return };
        if paths.iter().any(|pending| pending == path) {
            return;
        }
        if path.as_os_str().is_empty() || paths.len() >= MAX_DIRTY_PATHS {
            *self = Self::Full;
            return;
        }
        paths.push(path.to_owned());
    }

    fn reconcile(&mut self) {
        if !matches!(self, Self::Restart) {
            *self = Self::Full;
        }
    }
}

struct Events {
    root: PathBuf,
    index_directory: PathBuf,
    pending: Arc<Mutex<Batch>>,
    wake: mpsc::SyncSender<()>,
}

impl Events {
    fn change(&self, batch: &mut Batch, path: &Path) {
        let Ok(relative) = path.strip_prefix(&self.root) else {
            return;
        };
        if path.starts_with(&self.index_directory)
            && (self.index_directory != self.root
                || path.file_name().is_some_and(|name| {
                    matches!(
                        name.to_str(),
                        Some(
                            "collection.sqlite3"
                                | "collection.sqlite3-wal"
                                | "collection.sqlite3-shm"
                        )
                    )
                }))
        {
            return;
        }
        if relative.to_str().is_some() {
            batch.add(relative);
        }
    }
}

pub(super) struct Watch {
    pending: Arc<Mutex<Batch>>,
    wake: mpsc::Receiver<()>,
    _stream: native::Stream,
}

impl Watch {
    pub(super) fn start(root: &CollectionRoot, index_directory: PathBuf) -> Result<Self, String> {
        let (send, wake) = mpsc::sync_channel(1);
        let pending = Arc::new(Mutex::new(Batch::Paths(Vec::new())));
        let stream = native::Stream::start(Events {
            root: root.path().into(),
            index_directory,
            pending: pending.clone(),
            wake: send,
        })?;
        Ok(Self {
            pending,
            wake,
            _stream: stream,
        })
    }

    pub(super) fn next(&self) -> Option<Batch> {
        self.wake.recv_timeout(IDLE).ok()?;
        std::thread::sleep(DEBOUNCE);
        let mut pending = self.pending.lock().ok()?;
        let _ = self.wake.try_recv();
        match std::mem::replace(&mut *pending, Batch::Paths(Vec::new())) {
            Batch::Paths(paths) if paths.is_empty() => None,
            batch => Some(batch),
        }
    }
}

#[cfg(target_os = "macos")]
mod native {
    use super::{Batch, Events};
    use core_foundation::{
        array::{CFArray, CFArrayRef},
        base::{CFAllocatorRef, CFIndex, TCFType},
        string::{CFString, CFStringRef},
    };
    use dispatch2::{DispatchQueue, DispatchRetained};
    use std::{
        ffi::{c_char, c_void, CStr, OsStr},
        os::unix::ffi::OsStrExt,
        path::Path,
        ptr::{self, NonNull},
        slice,
    };

    const SINCE_NOW: u64 = u64::MAX;
    const NO_DEFER: u32 = 0x02;
    const WATCH_ROOT: u32 = 0x04;
    const FILE_EVENTS: u32 = 0x10;
    const RECONCILE: u32 = 0x01 | 0x02 | 0x04 | 0x08 | 0x40;
    const HISTORY_DONE: u32 = 0x10;
    const RESTART: u32 = 0x20 | 0x80;

    #[repr(C)]
    struct Context {
        version: CFIndex,
        info: *const c_void,
        retain: Option<unsafe extern "C" fn(*const c_void) -> *const c_void>,
        release: Option<unsafe extern "C" fn(*const c_void)>,
        description: Option<unsafe extern "C" fn(*const c_void) -> CFStringRef>,
    }

    type Callback = unsafe extern "C" fn(
        *const c_void,
        *const c_void,
        usize,
        *const c_void,
        *const u32,
        *const u64,
    );

    #[link(name = "CoreServices", kind = "framework")]
    extern "C" {
        fn FSEventStreamCreate(
            allocator: CFAllocatorRef,
            callback: Callback,
            context: *mut Context,
            paths: CFArrayRef,
            since: u64,
            latency: f64,
            flags: u32,
        ) -> *mut c_void;
        fn FSEventStreamSetDispatchQueue(stream: *mut c_void, queue: *mut DispatchQueue);
        fn FSEventStreamStart(stream: *mut c_void) -> u8;
        fn FSEventStreamStop(stream: *mut c_void);
        fn FSEventStreamInvalidate(stream: *mut c_void);
        fn FSEventStreamRelease(stream: *mut c_void);
    }

    pub(super) struct Stream {
        handle: NonNull<c_void>,
        queue: DispatchRetained<DispatchQueue>,
        _events: Box<Events>,
    }

    impl Stream {
        pub(super) fn start(events: Events) -> Result<Self, String> {
            let paths = CFArray::from_CFTypes(&[CFString::new(
                events.root.to_str().ok_or("资料集目录路径不是 UTF-8")?,
            )]);
            let events = Box::new(events);
            let mut context = Context {
                version: 0,
                info: (&*events as *const Events).cast(),
                retain: None,
                release: None,
                description: None,
            };
            let queue = DispatchQueue::new("com.sansan.deskmon.document-collection", None);
            // The stable boxed callback context stays alive until after the queue is drained.
            let handle = unsafe {
                NonNull::new(FSEventStreamCreate(
                    ptr::null(),
                    receive,
                    &mut context,
                    paths.as_concrete_TypeRef(),
                    SINCE_NOW,
                    0.12,
                    FILE_EVENTS | WATCH_ROOT | NO_DEFER,
                ))
                .ok_or("无法创建资料集目录监听")?
            };
            unsafe {
                FSEventStreamSetDispatchQueue(
                    handle.as_ptr(),
                    DispatchRetained::as_ptr(&queue).as_ptr(),
                );
                if FSEventStreamStart(handle.as_ptr()) == 0 {
                    FSEventStreamInvalidate(handle.as_ptr());
                    FSEventStreamRelease(handle.as_ptr());
                    queue.exec_sync(|| {});
                    return Err("无法启动资料集目录监听".into());
                }
            }
            Ok(Self {
                handle,
                queue,
                _events: events,
            })
        }
    }

    impl Drop for Stream {
        fn drop(&mut self) {
            unsafe {
                FSEventStreamStop(self.handle.as_ptr());
                FSEventStreamInvalidate(self.handle.as_ptr());
                FSEventStreamRelease(self.handle.as_ptr());
            }
            self.queue.exec_sync(|| {});
        }
    }

    unsafe extern "C" fn receive(
        _stream: *const c_void,
        info: *const c_void,
        count: usize,
        paths: *const c_void,
        flags: *const u32,
        _ids: *const u64,
    ) {
        if count == 0 {
            return;
        }
        // FILE_EVENTS without UseCFTypes supplies count C strings and count flag values.
        let events = unsafe { &*info.cast::<Events>() };
        let paths = unsafe { slice::from_raw_parts(paths.cast::<*const c_char>(), count) };
        let flags = unsafe { slice::from_raw_parts(flags, count) };
        let Ok(mut pending) = events.pending.lock() else {
            return;
        };
        for (&path, &flag) in paths.iter().zip(flags) {
            if flag & RESTART != 0 {
                *pending = Batch::Restart;
            } else if flag & RECONCILE != 0 {
                pending.reconcile();
            } else if flag & HISTORY_DONE == 0 && !path.is_null() {
                let path = unsafe { CStr::from_ptr(path) };
                events.change(&mut pending, Path::new(OsStr::from_bytes(path.to_bytes())));
            }
        }
        if !matches!(&*pending, Batch::Paths(paths) if paths.is_empty()) {
            let _ = events.wake.try_send(());
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod native {
    pub(super) struct Stream;

    impl Stream {
        pub(super) fn start(_events: super::Events) -> Result<Self, String> {
            Err("当前系统不支持资料集目录监听".into())
        }
    }
}
