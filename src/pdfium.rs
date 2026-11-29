//! The Windows adapter for PDFium's public C API.
use std::{
    ffi::{c_char, c_void},
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    ptr::{NonNull, null},
    sync::{Mutex, OnceLock},
};

use libloading::os::windows::{
    LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, Library,
};

type Handle = *mut c_void;

#[repr(C)]
struct FileAccess {
    length: u32,
    read: unsafe extern "C" fn(Handle, u32, *mut u8, u32) -> i32,
    context: Handle,
}

unsafe extern "C" fn read_block(context: Handle, start: u32, buffer: *mut u8, len: u32) -> i32 {
    // PDFium calls this while the document's boxed file is alive and under the API lock.
    let file = unsafe { &mut *context.cast::<File>() };
    let bytes = unsafe { std::slice::from_raw_parts_mut(buffer, len as usize) };
    i32::from(
        file.seek(SeekFrom::Start(u64::from(start)))
            .and_then(|_| file.read_exact(bytes))
            .is_ok(),
    )
}

macro_rules! pdfium_api {
    ($($func:ident: $symbol:ident($($arg:ty),*) $(-> $out:ty)?;)*) => {
        struct Api {
            $( $func: unsafe extern "system" fn($($arg),*) $(-> $out)?, )*
            _library: Library,
        }
        impl Api {
            fn load(path: &Path) -> Result<Self, String> {
                let path = path.canonicalize().map_err(|error| format!("Could not find PDFium ({error})."))?;
                let library = unsafe { Library::load_with_flags(&path, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS) }
                    .map_err(|error| format!("Could not load PDFium ({error})."))?;
                let api = unsafe { Self {
                    $( $func: *library.get(stringify!($symbol).as_bytes())
                        .map_err(|error| format!("PDFium is missing {} ({error}).", stringify!($symbol)))?, )*
                    _library: library,
                }};
                unsafe { (api.init)() };
                Ok(api)
            }
        }
    };
}

pdfium_api! {
    init: FPDF_InitLibrary();
    load_document: FPDF_LoadCustomDocument(*mut FileAccess, *const c_char) -> Handle;
    close_document: FPDF_CloseDocument(Handle);
    page_count: FPDF_GetPageCount(Handle) -> i32;
    load_page: FPDF_LoadPage(Handle, i32) -> Handle;
    close_page: FPDF_ClosePage(Handle);
    width: FPDF_GetPageWidthF(Handle) -> f32;
    height: FPDF_GetPageHeightF(Handle) -> f32;
    media: FPDFPage_GetMediaBox(Handle, *mut f32, *mut f32, *mut f32, *mut f32) -> i32;
    crop: FPDFPage_GetCropBox(Handle, *mut f32, *mut f32, *mut f32, *mut f32) -> i32;
    set_crop: FPDFPage_SetCropBox(Handle, f32, f32, f32, f32);
    rotation: FPDFPage_GetRotation(Handle) -> i32;
    create_bitmap: FPDFBitmap_CreateEx(i32, i32, i32, Handle, i32) -> Handle;
    close_bitmap: FPDFBitmap_Destroy(Handle);
    render: FPDF_RenderPageBitmap(Handle, Handle, i32, i32, i32, i32, i32, i32);
    load_text: FPDFText_LoadPage(Handle) -> Handle;
    close_text: FPDFText_ClosePage(Handle);
    char_count: FPDFText_CountChars(Handle) -> i32;
    unicode: FPDFText_GetUnicode(Handle, i32) -> u32;
    char_box: FPDFText_GetCharBox(Handle, i32, *mut f64, *mut f64, *mut f64, *mut f64) -> i32;
}

static API: OnceLock<Result<Api, String>> = OnceLock::new();
static NATIVE: Mutex<()> = Mutex::new(());

struct Owned {
    handle: NonNull<c_void>,
    close: unsafe extern "system" fn(Handle),
}

impl Owned {
    fn new(handle: Handle, close: unsafe extern "system" fn(Handle)) -> Option<Self> {
        Some(Self {
            handle: NonNull::new(handle)?,
            close,
        })
    }

    fn get(&self) -> Handle {
        self.handle.as_ptr()
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { (self.close)(self.get()) };
    }
}

pub(crate) struct Document {
    handle: Option<Owned>,
    _file: Box<File>,
    api: &'static Api,
}

impl Document {
    pub(crate) fn open(path: &Path, runtime: &Path) -> Result<Self, String> {
        let _guard = NATIVE.lock().unwrap_or_else(|error| error.into_inner());
        let api = API
            .get_or_init(|| Api::load(runtime))
            .as_ref()
            .map_err(Clone::clone)?;
        let mut file = Box::new(
            File::open(path).map_err(|error| format!("Could not read the PDF ({error})."))?,
        );
        let size = file.metadata().map_err(|error| error.to_string())?.len();
        let mut access = FileAccess {
            length: size
                .try_into()
                .map_err(|_| "PDFium cannot open a PDF of 4 GiB or larger.")?,
            read: read_block,
            context: (&mut *file as *mut File).cast(),
        };
        let handle =
            unsafe { Owned::new((api.load_document)(&mut access, null()), api.close_document) }
                .ok_or("Could not open the PDF with PDFium.")?;
        Ok(Self {
            handle: Some(handle),
            _file: file,
            api,
        })
    }

    pub(crate) fn page_count(&self) -> usize {
        let _guard = NATIVE.lock().unwrap_or_else(|error| error.into_inner());
        unsafe { (self.api.page_count)(self.handle.as_ref().unwrap().get()).max(0) as usize }
    }

    pub(crate) fn page<T>(
        &self,
        index: usize,
        read: impl FnOnce(Page<'_>) -> Result<T, String>,
    ) -> Result<T, String> {
        let _guard = NATIVE.lock().unwrap_or_else(|error| error.into_inner());
        let index = i32::try_from(index).map_err(|_| "The PDF page number is invalid.")?;
        let page = unsafe { (self.api.load_page)(self.handle.as_ref().unwrap().get(), index) };
        let handle = Owned::new(page, self.api.close_page).ok_or("Could not open the PDF page.")?;
        read(Page {
            handle: &handle,
            api: self.api,
        })
    }
}

impl Drop for Document {
    fn drop(&mut self) {
        let _guard = NATIVE.lock().unwrap_or_else(|error| error.into_inner());
        drop(self.handle.take());
    }
}

pub(crate) struct Page<'a> {
    handle: &'a Owned,
    api: &'a Api,
}

impl Page<'_> {
    pub(crate) fn media_box(&self) -> [f64; 4] {
        self.read_box(self.api.media)
            .unwrap_or([0., 0., 612., 792.])
    }

    pub(crate) fn crop_box(&self) -> [f64; 4] {
        self.read_box(self.api.crop)
            .unwrap_or_else(|| self.media_box())
    }

    fn read_box(
        &self,
        get: unsafe extern "system" fn(Handle, *mut f32, *mut f32, *mut f32, *mut f32) -> i32,
    ) -> Option<[f64; 4]> {
        let (mut l, mut b, mut r, mut t) = (0., 0., 0., 0.);
        let found = unsafe { get(self.handle.get(), &mut l, &mut b, &mut r, &mut t) };
        (found != 0 && l < r && b < t && [l, b, r, t].iter().all(|edge| edge.is_finite()))
            .then(|| [l, b, r, t].map(f64::from))
    }

    pub(crate) fn rotation(&self) -> i32 {
        unsafe { (self.api.rotation)(self.handle.get()) }
    }

    pub(crate) fn render(
        &self,
        pixels: &mut [u8],
        size: [usize; 2],
        normalized: bool,
        scale: f64,
    ) -> Result<(), String> {
        let [width, height] = size.map(|edge| edge as i32);
        let [left, bottom, right, top] = self.media_box();
        // For unrotated pages BabelDOC defines the canvas as [0, 0, MediaBox.right, MediaBox.top].
        // Rotated pages use the displayed crop rectangle and PDFium applies the inherent rotation.
        let offset = if normalized {
            unsafe {
                (self.api.set_crop)(
                    self.handle.get(),
                    left as f32,
                    bottom as f32,
                    right as f32,
                    top as f32,
                )
            };
            (left * scale).round() as i32
        } else {
            0
        };
        let bitmap = unsafe {
            (self.api.create_bitmap)(width, height, 3, pixels.as_mut_ptr().cast(), width * 4)
        };
        let bitmap = Owned::new(bitmap, self.api.close_bitmap)
            .ok_or("Could not initialize the page image bitmap.")?;
        let page = self.handle.get();
        let (render_width, render_height) = unsafe {
            (
                ((self.api.width)(page) as f64 * scale).ceil() as i32,
                ((self.api.height)(page) as f64 * scale).ceil() as i32,
            )
        };
        unsafe {
            (self.api.render)(
                bitmap.get(),
                page,
                offset,
                0,
                render_width,
                render_height,
                0,
                0x10,
            )
        };
        Ok(())
    }

    pub(crate) fn chars(&self, mut visit: impl FnMut(char, Option<[f64; 4]>)) {
        let text = unsafe { (self.api.load_text)(self.handle.get()) };
        let Some(text) = Owned::new(text, self.api.close_text) else {
            return;
        };
        unsafe {
            for i in 0..(self.api.char_count)(text.get()) {
                let Some(ch) = char::from_u32((self.api.unicode)(text.get(), i)) else {
                    continue;
                };
                let (mut l, mut b, mut r, mut t) = (0., 0., 0., 0.);
                let ok = (self.api.char_box)(text.get(), i, &mut l, &mut r, &mut b, &mut t);
                let bounds = [l, b, r, t];
                visit(
                    ch,
                    (ok != 0 && l <= r && b < t && bounds.iter().all(|n| n.is_finite()))
                        .then_some(bounds),
                );
            }
        }
    }
}
