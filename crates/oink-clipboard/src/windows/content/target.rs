use super::super::vfile;
use super::diagnostics::{HResultClass, Observation, Stage, reason_code};
use super::*;

pub(super) struct Binding {
    pub format: FORMATETC,
    pub representation: RepresentationId,
    alternatives: Vec<RepresentationId>,
    pub medium: Medium,
    pub foreign: bool,
    derived: bool,
}
impl Binding {
    fn bitmap_dib(&self) -> bool {
        self.derived && !self.foreign && self.format.cfFormat == 8
    }
}
type RenderedFormats = std::cell::RefCell<std::collections::HashMap<(u16, u32, i32), Arc<Vec<u8>>>>;
/// Owned remote data never contains apartment-bound COM pointers. Only this
/// IDataObject (built on the native worker) constructs handles for GetData.
pub(crate) struct Target {
    pub spec: NativeSpec,
    pub(crate) shortcut: Option<Arc<dyn crate::FileContents>>,
    bindings: Vec<Binding>,
    rendered: Option<RenderedFormats>,
}
impl Target {
    #[cfg(all(test, debug_assertions))]
    pub(crate) fn formats(&self) -> Vec<FORMATETC> {
        self.bindings.iter().map(|b| b.format).collect()
    }
    /// Native file controls occupy the source's positions. They are rebuilt by
    /// the file service, never moved behind every ordinary representation.
    pub(crate) fn formats_with_files(&self, files: &[FORMATETC]) -> Vec<FORMATETC> {
        let mut output = Vec::new();
        let mut included = vec![false; files.len()];
        for rep in self.spec.inventory.wanted(ClipPlatform::Windows) {
            if matches!(rep.data, RepresentationData::File(_)) {
                let original = format_id(&rep.format);
                for (index, file) in files.iter().enumerate() {
                    let matches = original.is_none_or(|cf| cf == file.cfFormat || cf == 15);
                    if matches && !included[index] {
                        output.push(*file);
                        included[index] = true;
                    }
                }
            } else {
                output.extend(
                    self.bindings
                        .iter()
                        .filter(|binding| binding.representation == rep.id && !binding.bitmap_dib())
                        .map(|binding| binding.format),
                );
            }
        }
        for (index, file) in files.iter().enumerate() {
            if !included[index] {
                output.push(*file);
            }
        }
        // Keep the original order (in particular PNG before the extra DIB).
        output.extend(self.bindings.iter().filter(|b| b.bitmap_dib()).map(|b| b.format));
        output
    }
    fn bindings<'a>(&'a self, f: &'a FORMATETC) -> impl Iterator<Item = &'a Binding> {
        self.bindings.iter().filter(|b| {
            b.format.cfFormat == f.cfFormat
                && b.format.dwAspect == f.dwAspect
                && b.format.lindex == f.lindex
                && b.format.tymed & f.tymed != 0
                && f.ptd.is_null()
        })
    }
    pub(crate) fn check(&self, f: &FORMATETC) -> bool {
        self.bindings(f).next().is_some()
    }
    pub(crate) fn get(&self, f: &FORMATETC, observe: impl Fn() -> Observation) -> windows::core::Result<STGMEDIUM> {
        let mut failure = windows::core::Error::from(DV_E_FORMATETC);
        for binding in self.bindings(f) {
            for representation in std::iter::once(binding.representation).chain(binding.alternatives.iter().copied()) {
                let mut trace = crate::copy_diagnostics::Read::begin(
                    self.spec.inventory.id,
                    crate::copy_diagnostics::Stage::NativeRead,
                    representation,
                    crate::copy_diagnostics::format(
                        content::find(&self.spec.inventory, representation).and_then(|r| r.standard),
                    ),
                    crate::copy_diagnostics::Channel::Native,
                );
                let began = observe();
                let mut stage = Stage::Open;
                let mut reason = 0;
                let result = self
                    .read_medium(f, binding, representation, &mut stage, &mut reason, &mut trace)
                    .inspect_err(|error| {
                        if content::native_read::timed_out() {
                            return;
                        }
                        // Sample at the failure, not merely at entry: a blocking read may
                        // outlive this object's ownership of the clipboard. Never log COM
                        // pointers, source identity, format names, paths or error text.
                        let failed = observe();
                        tracing::warn!(
                            clipboard_object = failed.object,
                            clipboard_offer = self.spec.inventory.id.clip.seq,
                            clipboard_generation = self.spec.inventory.id.generation,
                            clipboard_representation = representation.0,
                            clipboard_stage = stage as u8,
                            clipboard_reason = reason,
                            clipboard_hresult_class = HResultClass::from_code(error.code()) as u8,
                            clipboard_hresult = error.code().0 as u32,
                            clipboard_state_begin = began.state as u8,
                            clipboard_state = failed.state as u8,
                            clipboard_replacement = failed.replacement,
                            "native clipboard representation unavailable"
                        );
                    });
                match result {
                    Ok(mut value) => {
                        if content::native_read::timed_out() {
                            trace.failure(&content::unavailable(Unavailable::NoProgress));
                            // A tolerant translator cannot turn an expired read
                            // into a successful partial paste.
                            // SAFETY: this callback exclusively owns the medium.
                            unsafe {
                                windows::Win32::System::Ole::ReleaseStgMedium(&mut value);
                            }
                            return Err(STG_E_READFAULT.into());
                        }
                        return Ok(value);
                    }
                    Err(error) => {
                        trace.failure(&content::unavailable(if content::native_read::timed_out() {
                            Unavailable::NoProgress
                        } else {
                            match reason {
                                1 => Unavailable::Unsupported,
                                2 => Unavailable::LimitExceeded,
                                3 => Unavailable::Superseded,
                                5 => Unavailable::Cancelled,
                                6 => Unavailable::NoSuchItem,
                                7 => Unavailable::Permission,
                                8 => Unavailable::NoProgress,
                                9 => Unavailable::StorageFull,
                                10 => Unavailable::InvalidData,
                                _ => Unavailable::ReadFailed,
                            }
                        }));
                        if content::native_read::timed_out() {
                            return Err(error);
                        }
                        failure = error;
                    }
                }
            }
        }
        Err(failure)
    }
    fn read_medium(
        &self,
        f: &FORMATETC,
        binding: &Binding,
        representation_id: RepresentationId,
        stage: &mut Stage,
        reason: &mut u8,
        trace: &mut crate::copy_diagnostics::Read,
    ) -> windows::core::Result<STGMEDIUM> {
        if f.cfFormat as u32 == super::super::formats().preferred_drop_effect
            && (self.spec.inventory.items.iter().any(|item| item.file.is_some()) || self.spec.inventory.has_promises())
        {
            // Target effects apply to the received copy only; source completion stays COPY.
            *stage = Stage::RestoreMedium;
            return medium::restore(Medium::HGlobal, &3u32.to_le_bytes());
        }
        // Hover consumers may request text/HTML/URL on every DragOver. A
        // completed remote slot still opens a leased file and converts bytes;
        // doing that repeatedly on the OLE STA stalls feedback. Cache successful
        // HGLOBAL renderings lazily for this drag only, never before Begin.
        // No borrow survives provider/COM calls (which can reenter the STA), and
        // each caller still receives a fresh independently owned medium.
        let cache = self.rendered.as_ref().filter(|_| binding.medium == Medium::HGlobal);
        let key = (f.cfFormat, f.dwAspect, f.lindex);
        let cached = cache.and_then(|cache| cache.borrow().get(&key).cloned());
        if let Some(bytes) = cached {
            trace.success(bytes.len() as u64);
            *stage = Stage::RestoreMedium;
            return medium::restore(binding.medium, &bytes);
        }
        let result = (|| {
            let context = oink_foundation::drag_trace::Context {
                offer: self.spec.inventory.id.clip.seq,
                representation: representation_id.0,
                ..oink_foundation::drag_trace::Context::current()
            };
            let opened =
                oink_foundation::drag_trace::Trace::new(oink_foundation::drag_trace::stage::NATIVE_OPEN, context);
            let result = opened.scope(|| self.spec.contents.open(representation_id));
            opened.io(&result);
            drop(opened);
            let mut reader = result?;
            *stage = Stage::Read;
            let read =
                oink_foundation::drag_trace::Trace::new(oink_foundation::drag_trace::stage::NATIVE_READ, context);
            let result = content::read_all(&mut reader);
            read.io(&result);
            drop(read);
            let bytes = result?;
            if !binding.foreign && !binding.derived {
                return Ok(bytes);
            }
            if binding.bitmap_dib() {
                *stage = Stage::Convert;
                return super::super::image::bitmap_to_dib(bytes).map_err(|e| content::unavailable(e.reason()));
            }
            *stage = Stage::Decode;
            let representation = content::find(&self.spec.inventory, representation_id)
                .ok_or_else(|| content::unavailable(Unavailable::NoSuchItem))?;
            if representation.standard == Some(StandardFormat::Url) {
                let format_name = match name(f.cfFormat) {
                    Some(NativeFormat::WindowsRegistered(name)) => name,
                    Some(NativeFormat::WindowsPredefined(13)) => "CF_UNICODETEXT".into(),
                    _ => return Err(content::unavailable(Unavailable::Unsupported)),
                };
                let link = if binding.foreign {
                    content::url::Link::decode(&bytes)?
                } else {
                    content::url::capture(
                        self.spec.contents.as_ref(),
                        &self.spec.inventory,
                        representation,
                        &bytes,
                        false,
                    )?
                };
                return link.render(ClipPlatform::Windows, &format_name);
            }
            let standard = if binding.foreign {
                content::decode_standard(representation, &bytes)?
            } else {
                WindowsTranslator.standard_with_source(representation, &bytes, self.spec.contents.as_ref())?
            };
            if binding.derived && matches!(f.cfFormat, 1 | 7 | 16) {
                let text = standard
                    .iter()
                    .find_map(|data| match data {
                        ClipData::Text(text) => Some(text),
                        _ => None,
                    })
                    .ok_or_else(|| content::unavailable(Unavailable::Unsupported))?;
                let locale_rep = self
                    .spec
                    .inventory
                    .items
                    .iter()
                    .flat_map(|item| &item.representations)
                    .find(|rep| rep.format == NativeFormat::WindowsPredefined(16));
                let locale = if let Some(rep) = locale_rep {
                    let mut reader = self.spec.contents.open(rep.id)?;
                    let bytes = content::read_all(&mut reader)?;
                    Some(u32::from_le_bytes(
                        bytes
                            .get(..4)
                            .ok_or_else(|| content::unavailable(Unavailable::InvalidData))?
                            .try_into()
                            .unwrap(),
                    ))
                } else {
                    None
                };
                return legacy_text(text, f.cfFormat, locale);
            }
            *stage = Stage::Convert;
            super::super::prepare(&standard, self.spec.sensitivity)
                .into_iter()
                .find(|(cf, _)| *cf == f.cfFormat as u32)
                .map(|(_, bytes)| bytes)
                .ok_or_else(|| content::unavailable(Unavailable::Unsupported))
        })();
        let bytes = result.map_err(|error| {
            *reason = reason_code(content::reason(&error));
            windows::core::Error::from(STG_E_READFAULT)
        })?;
        trace.success(bytes.len() as u64);
        if binding.medium == Medium::File {
            *stage = Stage::FileMedium;
            return file_medium(&bytes);
        }
        *stage = Stage::RestoreMedium;
        let medium = medium::restore(binding.medium, &bytes)?;
        if let Some(cache) = cache {
            cache.borrow_mut().insert(key, Arc::new(bytes));
        }
        Ok(medium)
    }
}
/// Legacy text uses the LCID's code page, so CF_LOCALE and the bytes agree.
/// Refuse substitutions: adding an equivalent format must not corrupt Unicode.
fn legacy_text(text: &str, format: u16, locale: Option<u32>) -> io::Result<Vec<u8>> {
    use windows::Win32::Globalization::*;
    let invalid = || content::unavailable(Unavailable::Unsupported);
    // SAFETY: thread locale lookup has no pointer arguments.
    let locale = locale.unwrap_or_else(|| unsafe { GetThreadLocale() });
    if format == 16 {
        return Ok(locale.to_le_bytes().to_vec());
    }
    let kind = if format == 1 {
        LOCALE_IDEFAULTANSICODEPAGE
    } else {
        LOCALE_IDEFAULTCODEPAGE
    };
    let mut number = [0u16; 16];
    // SAFETY: writable UTF-16 output buffer, no LOCALE_RETURN_NUMBER flag.
    let len = unsafe { GetLocaleInfoW(locale, kind, Some(&mut number)) };
    if len <= 1 {
        return Err(invalid());
    }
    let codepage: u32 = String::from_utf16(&number[..len as usize - 1])
        .map_err(|_| invalid())?
        .parse()
        .map_err(|_| invalid())?;
    if text.contains('\0') {
        return Err(invalid());
    }
    let text = super::super::html::lf_to_crlf(text);
    let wide: Vec<_> = text.encode_utf16().collect();
    if wide.is_empty() {
        return Ok(vec![0]);
    }
    let flags = if codepage == 65001 {
        WC_ERR_INVALID_CHARS
    } else {
        WC_NO_BEST_FIT_CHARS
    };
    let mut used = windows::core::BOOL(0);
    // UTF-8 forbids the default-character out pointer; exact roundtrip below
    // applies to both UTF-8 and legacy code pages.
    let default = if codepage == 65001 {
        None
    } else {
        Some(&mut used as *mut _)
    };
    // SAFETY: query length, then allocate exactly that output size.
    let n = unsafe { WideCharToMultiByte(codepage, flags, &wide, None, None, default) };
    if n <= 0 {
        return Err(invalid());
    }
    let mut bytes = vec![0; n as usize];
    // SAFETY: bytes has exactly the length returned by the size query above.
    let n = unsafe { WideCharToMultiByte(codepage, flags, &wide, Some(&mut bytes), None, default) };
    if n <= 0 || used.as_bool() || super::super::decode_codepage(&bytes, codepage)? != text {
        return Err(invalid());
    }
    bytes.push(0);
    Ok(bytes)
}
fn foreign_ids(rep: &Representation, clipboard: bool) -> Vec<u16> {
    let formats = super::super::formats();
    match rep.standard {
        Some(StandardFormat::Text) => vec![13],
        Some(StandardFormat::Html) => vec![formats.html as u16],
        Some(StandardFormat::Rtf) => vec![formats.rtf as u16],
        // Clipboard history requests the first OLE bitmap representation. On
        // Windows 11 it wraps DIBV5 in a BMP with bfOffBits=14, which WIC cannot
        // decode. DIB24 survives that wrapper. Keep PNG first for lossless/alpha
        // consumers and retain DIBV5 for applications explicitly requesting it;
        // only the order of these derived equivalents changes, not lazy reads.
        Some(StandardFormat::Png) if clipboard => vec![formats.png as u16, 8, 17],
        Some(StandardFormat::Png) => vec![formats.png as u16, 17, 8],
        Some(StandardFormat::Privacy) => {
            let (NativeFormat::Mac(name), RepresentationData::Inline(bytes)) = (&rep.format, &rep.data) else {
                return Vec::new();
            };
            super::super::prepare(
                &[crate::formats::custom(ClipPlatform::Mac, name, bytes.clone())],
                crate::Sensitivity::Normal,
            )
            .into_iter()
            .map(|(cf, _)| cf as u16)
            .collect()
        }
        _ => Vec::new(),
    }
}
pub(crate) fn build_drag(spec: NativeSpec) -> Result<Target, ClipboardError> {
    let mut target = build_inner(spec, false)?;
    target.rendered = Some(Default::default());
    Ok(target)
}
pub(crate) fn build(spec: NativeSpec) -> Result<Target, ClipboardError> {
    build_inner(spec, true)
}
fn build_inner(mut spec: NativeSpec, clipboard: bool) -> Result<Target, ClipboardError> {
    let foreign = spec.inventory.platform != ClipPlatform::Windows;
    if clipboard && !foreign {
        // Windows 11 (26200.9711) history selects the first OLE bitmap and wraps
        // DIBV5 with bfOffBits=14, which WIC cannot decode. A native OLE comparison
        // decodes the same pixels with DIB first. Reorder only these equivalent
        // ordinary bitmap slots within each item of this target's inventory:
        // formats_with_files rebuilds enumeration from that inventory as well.
        // Other positions, explicit PNG/V5 bytes, lazy reads and drag order stay
        // intact; the source provider still reads by the original representation IDs.
        for item in &mut spec.inventory.items {
            let bitmap = |cf| {
                item.representations.iter().position(|rep| {
                    rep.format == NativeFormat::WindowsPredefined(cf)
                        && rep.medium == Medium::HGlobal
                        && rep.aspect == DVASPECT_CONTENT.0
                        && rep.index == -1
                        && !matches!(
                            rep.data,
                            RepresentationData::File(_) | RepresentationData::Unavailable(_)
                        )
                })
            };
            if let (Some(v5), Some(dib)) = (bitmap(17), bitmap(8))
                && v5 < dib
            {
                item.representations.swap(v5, dib);
            }
        }
    }
    let mut bindings = Vec::<Binding>::new();
    for rep in spec.inventory.wanted(ClipPlatform::Windows) {
        if matches!(rep.data, RepresentationData::File(_)) {
            continue;
        }
        let ids = if foreign {
            if rep.standard == Some(StandardFormat::Url) {
                let item = spec
                    .inventory
                    .items
                    .iter()
                    .find(|item| item.representations.iter().any(|r| r.id == rep.id))
                    .ok_or(ClipboardError::Unsupported)?;
                content::url::names(item, ClipPlatform::Windows)
                    .into_iter()
                    .filter_map(|name| {
                        if name == "CF_UNICODETEXT" {
                            Some(13)
                        } else {
                            format_id(&NativeFormat::WindowsRegistered(name))
                        }
                    })
                    .collect()
            } else {
                foreign_ids(rep, clipboard)
            }
        } else {
            vec![format_id(&rep.format).ok_or(ClipboardError::Unsupported)?]
        };
        for cf in ids {
            let medium = if foreign { Medium::HGlobal } else { rep.medium };
            let aspect = if foreign { DVASPECT_CONTENT.0 } else { rep.aspect };
            let index = if foreign { -1 } else { rep.index };
            if foreign
                && let Some(existing) = bindings.iter_mut().find(|b| {
                    b.format.cfFormat == cf
                        && b.format.dwAspect == aspect
                        && b.format.lindex == index
                        && b.medium == medium
                })
            {
                // One FORMATETC can have several independently readable source
                // candidates. Keep all of them behind the single native type.
                existing.alternatives.push(rep.id);
                continue;
            }
            bindings.push(Binding {
                format: FORMATETC {
                    cfFormat: cf,
                    ptd: std::ptr::null_mut(),
                    dwAspect: aspect,
                    lindex: index,
                    tymed: medium::tymed(medium),
                },
                representation: rep.id,
                alternatives: Vec::new(),
                medium,
                foreign,
                derived: false,
            });
        }
    }
    // Win10 19045 synthesizes a V5 from CF_BITMAP with a second copy of
    // the RGB masks in front of the pixels. Asking for V5 first corrupts
    // the subsequent DIB too (the last three pixels are already gone).
    // Supply a plain BI_RGB DIB on demand so Windows derives V5 from it.
    // Do not replace native DIB/V5, reorder PNG, or change drag targets.
    let needs_bitmap_dib = clipboard && !foreign && !bindings.iter().any(|b| matches!(b.format.cfFormat, 8 | 17));
    // Append missing equivalents after every original representation. An
    // original format wins even if its bytes are temporarily unavailable.
    for rep in spec.inventory.wanted(ClipPlatform::Windows) {
        let ids = match rep.standard {
            Some(StandardFormat::Png)
                if needs_bitmap_dib
                    && rep.format == NativeFormat::WindowsPredefined(2)
                    && rep.medium == Medium::Bitmap
                    && rep.aspect == DVASPECT_CONTENT.0
                    && rep.index == -1 =>
            {
                vec![8]
            }
            Some(StandardFormat::Text) if foreign || rep.format == NativeFormat::WindowsPredefined(13) => {
                vec![1, 7, 16]
            }
            Some(StandardFormat::Url) => {
                let item = spec
                    .inventory
                    .items
                    .iter()
                    .find(|item| item.representations.iter().any(|r| r.id == rep.id))
                    .ok_or(ClipboardError::Unsupported)?;
                if content::url::names(item, ClipPlatform::Windows)
                    .iter()
                    .any(|n| n == "HTML Format")
                {
                    vec![super::super::formats().html as u16]
                } else {
                    vec![]
                }
            }
            _ => vec![],
        };
        for cf in ids {
            if let Some(existing) = bindings.iter_mut().find(|b| b.format.cfFormat == cf) {
                if existing.derived {
                    existing.alternatives.push(rep.id);
                }
                continue;
            }
            bindings.push(Binding {
                format: FORMATETC {
                    cfFormat: cf,
                    ptd: std::ptr::null_mut(),
                    dwAspect: DVASPECT_CONTENT.0,
                    lindex: -1,
                    tymed: TYMED_HGLOBAL.0 as u32,
                },
                representation: rep.id,
                alternatives: vec![],
                medium: Medium::HGlobal,
                foreign,
                derived: true,
            });
        }
    }
    Ok(Target {
        shortcut: super::shortcut::Shortcut::for_spec(&spec),
        spec,
        bindings,
        rendered: None,
    })
}
pub(crate) fn set_clipboard_guarded(
    mut spec: NativeSpec,
    guard: crate::content::ReaderGuard,
) -> Result<u64, ClipboardError> {
    struct NoFiles;
    impl crate::FileContents for NoFiles {
        fn open(&self, _: usize) -> io::Result<crate::FileReader> {
            Err(content::unavailable(Unavailable::NoSuchItem))
        }
    }
    spec.prepare_promises()
        .map_err(|error| ClipboardError::ContentUnavailable(content::reason(&error)))?;
    let formats = super::super::formats();
    let with_files = !spec.files.is_empty();
    let cloud = spec.file_contents.as_ref().and_then(|contents| {
        super::super::cloud::Offer::new(spec.files.clone(), contents.clone(), Some(&spec.inventory))
    });
    if with_files
        && cloud.is_none()
        && spec
            .file_contents
            .as_ref()
            .and_then(|files| files.namespace())
            .is_some_and(|files| files.requires_native_files())
    {
        return Err(ClipboardError::FileProviderUnavailable);
    }
    let file_spec = vfile::Spec {
        cloud,
        descriptors: super::super::files::descriptors(&spec.files),
        // The Oink clip marker: this clip's identity only, never content
        // (crate::dedupe), served as an ordinary HGLOBAL format.
        fixed: crate::dedupe::marker(spec.inventory.id)
            .zip(super::format_id(&NativeFormat::WindowsRegistered(
                crate::dedupe::MARKER_WINDOWS.into(),
            )))
            .map(|(marker, cf)| vec![(u32::from(cf), marker)])
            .unwrap_or_default(),
        contents: spec.file_contents.clone().unwrap_or_else(|| Arc::new(NoFiles)),
        cf_descriptor: formats.file_descriptor,
        cf_contents: formats.file_contents,
    };
    let target = build(spec)?;
    guard().map_err(|_| ClipboardError::Busy)?;
    vfile::set_native(file_spec, with_files, target)
}

// With pUnkForRelease set, ReleaseStgMedium delegates TYMED_FILE cleanup to this
// owner. OLE frees the filename; this owner deletes the temporary medium file.
// Its lifetime belongs to GetData/ReleaseStgMedium, not a received-file cache.
// https://learn.microsoft.com/windows/win32/api/ole2/nf-ole2-releasestgmedium
#[windows::core::implement(ISequentialStream, Agile = false)]
struct FileOwner {
    _file: tempfile::TempPath,
}
impl ISequentialStream_Impl for FileOwner_Impl {
    fn Read(&self, _: *mut core::ffi::c_void, _: u32, _: *mut u32) -> windows::core::HRESULT {
        windows::Win32::Foundation::E_NOTIMPL
    }
    fn Write(&self, _: *const core::ffi::c_void, _: u32, _: *mut u32) -> windows::core::HRESULT {
        windows::Win32::Foundation::E_NOTIMPL
    }
}
fn file_medium(bytes: &[u8]) -> windows::core::Result<STGMEDIUM> {
    use std::{io::Write, mem::ManuallyDrop, os::windows::ffi::OsStrExt};
    use windows::core::{Interface, PWSTR};
    let mut file = tempfile::Builder::new()
        .prefix("oink-medium-")
        .tempfile()
        .map_err(|_| windows::core::Error::from(STG_E_READFAULT))?;
    file.write_all(bytes)
        .map_err(|_| windows::core::Error::from(STG_E_READFAULT))?;
    let file = file.into_temp_path();
    let wide: Vec<u16> = file.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: allocation includes the NUL terminator. FileOwner owns the
    // temporary file; ReleaseStgMedium owns the filename allocation.
    unsafe {
        let name = CoTaskMemAlloc(wide.len() * 2).cast::<u16>();
        if name.is_null() {
            return Err(windows::Win32::Foundation::E_OUTOFMEMORY.into());
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), name, wide.len());
        let owner: ISequentialStream = FileOwner { _file: file }.into();
        Ok(STGMEDIUM {
            tymed: TYMED_FILE.0 as u32,
            u: STGMEDIUM_0 {
                lpszFileName: PWSTR(name),
            },
            pUnkForRelease: ManuallyDrop::new(Some(owner.cast()?)),
        })
    }
}

#[cfg(all(test, debug_assertions))]
pub(crate) mod tests {
    use super::*;
    pub(crate) fn screenshot_spec() -> NativeSpec {
        // The source exposes a bitmap and a PNG stream, with no native DIB/V5.
        let bitmap = [
            3i32.to_le_bytes().as_slice(),
            2i32.to_le_bytes().as_slice(),
            &[255, 0, 0, 0, 0, 255, 255, 0, 0, 0, 0, 0],
            &[0, 0, 255, 0, 0, 255, 0, 0, 255, 255, 255, 0],
        ]
        .concat();
        let mut source = crate::content::url::tests::source(
            ClipPlatform::Windows,
            &[("CF_BITMAP", bitmap), ("PNG", crate::dnd::preview::asymmetric_png())],
        );
        let reps = &mut source.inventory.items[0].representations;
        reps[0].format = NativeFormat::WindowsPredefined(2);
        reps[0].medium = Medium::Bitmap;
        reps[1].medium = Medium::Stream;
        for rep in reps {
            rep.standard = Some(StandardFormat::Png);
            rep.data = RepresentationData::Reader {
                size: ContentSize::Unknown,
            };
        }
        NativeSpec {
            inventory: source.inventory(),
            contents: Arc::new(source),
            files: vec![],
            file_contents: None,
            sensitivity: crate::Sensitivity::Normal,
        }
    }

    #[test]
    fn only_clipboard_bitmaps_without_native_dibs_add_a_trailing_dib() {
        super::super::tests::sta(|| {
            let ids = |target: Target| {
                target
                    .formats_with_files(&[])
                    .into_iter()
                    .map(|f| f.cfFormat)
                    .collect::<Vec<_>>()
            };
            let png = super::super::super::formats().png as u16;
            assert_eq!(ids(build(screenshot_spec()).unwrap()), [2, png, 8]);
            assert_eq!(ids(build_drag(screenshot_spec()).unwrap()), [2, png]);
            for cf in [8, 17] {
                let mut spec = screenshot_spec();
                let reps = &mut spec.inventory.items[0].representations;
                let mut native = reps[0].clone();
                native.id = RepresentationId(3);
                native.format = NativeFormat::WindowsPredefined(cf);
                native.medium = Medium::HGlobal;
                reps.push(native);
                assert_eq!(ids(build(spec).unwrap()), [2, png, cf]);
            }
        });
    }

    #[test]
    fn clipboard_and_drag_return_fresh_streams_at_the_payload_end() {
        super::super::tests::sta(|| {
            let expected = crate::dnd::preview::asymmetric_png();
            for target in [
                build(screenshot_spec()).unwrap(),
                build_drag(screenshot_spec()).unwrap(),
            ] {
                let format = target
                    .formats()
                    .into_iter()
                    .find(|f| f.tymed == TYMED_ISTREAM.0 as u32)
                    .unwrap();
                let read = || {
                    let mut medium = target
                        .get(&format, || diagnostics::Publication::new().observe(None))
                        .unwrap();
                    // SAFETY: the target returned an owned IStream medium. Retain
                    // one COM reference on this STA before releasing the medium.
                    unsafe {
                        assert_eq!(medium.tymed, TYMED_ISTREAM.0 as u32);
                        let stream = medium.u.pstm.as_ref().unwrap().clone();
                        ReleaseStgMedium(&mut medium);
                        stream
                    }
                };
                let first = read();
                // SAFETY: both streams remain local to this STA. Check the
                // delivered position before any helper can rewind the stream.
                unsafe {
                    let mut pos = 0;
                    first.Seek(0, STREAM_SEEK_CUR, Some(&mut pos)).unwrap();
                    assert_eq!(pos, expected.len() as u64);
                    first.Seek(0, STREAM_SEEK_SET, None).unwrap();
                    let second = read();
                    second.Seek(0, STREAM_SEEK_CUR, Some(&mut pos)).unwrap();
                    assert_eq!(pos, expected.len() as u64);
                    let mut stat = STATSTG::default();
                    second.Stat(&mut stat, STATFLAG_NONAME).unwrap();
                    assert_eq!(stat.cbSize, pos);
                    let mut bytes = vec![0u8; expected.len()];
                    let mut count = 0;
                    first
                        .Read(bytes.as_mut_ptr().cast(), bytes.len() as u32, Some(&mut count))
                        .ok()
                        .unwrap();
                    assert_eq!(count as usize, expected.len());
                    assert_eq!(bytes, expected);
                }
            }
        });
    }

    pub(crate) fn chrome_native(delay: std::time::Duration) -> (NativeSpec, Arc<std::sync::atomic::AtomicUsize>) {
        use crate::content::url::tests::{Projected, source};
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Counted {
            source: Projected,
            opens: Arc<AtomicUsize>,
            delay: std::time::Duration,
        }
        impl Provider for Counted {
            fn inventory(&self) -> Inventory {
                self.source.inventory()
            }
            fn translator(&self) -> Arc<dyn Translator> {
                self.source.translator()
            }
            fn open(&self, id: RepresentationId) -> io::Result<crate::FileReader> {
                self.opens.fetch_add(1, Ordering::Relaxed);
                std::thread::sleep(self.delay);
                if matches!(id, RepresentationId(2 | 4)) {
                    self.source.0.open(id)
                } else {
                    self.source.open(id)
                }
            }
        }
        let mut memory = source(
            ClipPlatform::Mac,
            &[
                ("public.utf8-plain-text", b"default".to_vec()),
                (
                    "public.html",
                    b"<a href=\"https://example.invalid/\">default</a>".to_vec(),
                ),
                ("public.url", b"https://example.invalid/".to_vec()),
                ("public.png", crate::dnd::preview::asymmetric_png()),
            ],
        );
        memory.inventory.items[0].representations[1].standard = Some(StandardFormat::Html);
        memory.inventory.items[0].representations[3].standard = Some(StandardFormat::Png);
        let inventory = memory.inventory();
        let opens = Arc::new(AtomicUsize::new(0));
        (
            NativeSpec {
                inventory,
                contents: Arc::new(Counted {
                    source: Projected(memory, ClipPlatform::Windows),
                    opens: opens.clone(),
                    delay,
                }),
                files: vec![],
                file_contents: None,
                sensitivity: crate::Sensitivity::Normal,
            },
            opens,
        )
    }
    #[test]
    fn foreign_image_history_prefers_dib_without_eager_reads_or_losing_alpha_formats() {
        super::super::tests::sta(|| {
            let (spec, opens) = chrome_native(std::time::Duration::ZERO);
            let drag = build_drag(spec.clone()).unwrap();
            let png = super::super::super::formats().png as u16;
            assert_eq!(
                drag.formats()
                    .iter()
                    .filter(|f| [png, 8, 17].contains(&f.cfFormat))
                    .map(|f| f.cfFormat)
                    .collect::<Vec<_>>(),
                [png, 17, 8]
            );
            let target = build(spec).unwrap();
            let formats = target.formats();
            let png = super::super::super::formats().png as u16;
            let image_formats: Vec<_> = formats
                .iter()
                .filter(|f| [png, 8, 17].contains(&f.cfFormat))
                .map(|f| f.cfFormat)
                .collect();
            assert_eq!(image_formats, [png, 8, 17]);
            assert_eq!(opens.load(std::sync::atomic::Ordering::Relaxed), 0);
            for (format, header, depth) in [(8, 40_u32, 24_u16), (17, 124, 32)] {
                let f = formats.iter().find(|f| f.cfFormat == format).unwrap();
                let mut value = target
                    .get(f, || super::diagnostics::Publication::new().observe(None))
                    .unwrap();
                let bytes = medium::serialize(&value, Medium::HGlobal).unwrap();
                // SAFETY: get returned this owned medium; release it exactly once.
                unsafe { ReleaseStgMedium(&mut value) };
                assert_eq!(&bytes[..4], &header.to_le_bytes());
                assert_eq!(&bytes[14..16], &depth.to_le_bytes());
                assert!(super::super::super::image::dib_to_png(&bytes).is_ok());
                if format == 17 {
                    assert_eq!(&bytes[52..56], &0xff00_0000_u32.to_le_bytes());
                }
            }
        });
    }
    #[test]
    fn windows_image_history_prefers_dib_preserving_other_formats_and_lazy_bytes() {
        use crate::content::url::tests::source;
        use std::sync::atomic::{AtomicUsize, Ordering};
        super::super::tests::sta(|| {
            struct Counted {
                inner: crate::content::url::tests::Memory,
                opens: Arc<AtomicUsize>,
            }
            impl Provider for Counted {
                fn inventory(&self) -> Inventory {
                    self.inner.inventory()
                }
                fn translator(&self) -> Arc<dyn Translator> {
                    self.inner.translator()
                }
                fn open(&self, id: RepresentationId) -> io::Result<crate::FileReader> {
                    self.opens.fetch_add(1, Ordering::Relaxed);
                    self.inner.open(id)
                }
            }
            let png = super::super::super::formats().png as u16;
            let image = super::super::super::prepare(
                &[crate::ClipData::Png(crate::dnd::preview::asymmetric_png())],
                crate::Sensitivity::Normal,
            );
            let dib = image.iter().find(|(cf, _)| *cf == 8).unwrap().1.clone();
            let v5 = image.iter().find(|(cf, _)| *cf == 17).unwrap().1.clone();
            let png_bytes = image.iter().find(|(cf, _)| *cf == png as u32).unwrap().1.clone();
            let mut memory = source(
                ClipPlatform::Windows,
                &[
                    ("before", vec![1]),
                    ("v5", v5.clone()),
                    ("between", vec![2]),
                    ("PNG", png_bytes.clone()),
                    ("dib", dib.clone()),
                    ("after", vec![3]),
                ],
            );
            memory.inventory.items[0].representations[1].format = NativeFormat::WindowsPredefined(17);
            memory.inventory.items[0].representations[4].format = NativeFormat::WindowsPredefined(8);
            let original: Vec<_> = memory.inventory.items[0]
                .representations
                .iter()
                .map(|r| format_id(&r.format).unwrap())
                .collect();
            let opens = Arc::new(AtomicUsize::new(0));
            let spec = NativeSpec {
                inventory: memory.inventory(),
                contents: Arc::new(Counted {
                    inner: memory,
                    opens: opens.clone(),
                }),
                files: vec![],
                file_contents: None,
                sensitivity: crate::Sensitivity::Normal,
            };
            assert_eq!(
                build_drag(spec.clone())
                    .unwrap()
                    .formats()
                    .iter()
                    .map(|f| f.cfFormat)
                    .collect::<Vec<_>>(),
                original
            );
            let target = build(spec).unwrap();
            let mut expected = original;
            expected.swap(1, 4);
            assert_eq!(
                target.formats().iter().map(|f| f.cfFormat).collect::<Vec<_>>(),
                expected
            );
            assert_eq!(
                target
                    .formats_with_files(&[])
                    .iter()
                    .map(|f| f.cfFormat)
                    .collect::<Vec<_>>(),
                expected
            );
            assert_eq!(opens.load(Ordering::Relaxed), 0);
            for (cf, expected) in [(8, dib), (17, v5), (png, png_bytes)] {
                let format = target.formats().into_iter().find(|f| f.cfFormat == cf).unwrap();
                let mut value = target
                    .get(&format, || super::diagnostics::Publication::new().observe(None))
                    .unwrap();
                assert_eq!(medium::serialize(&value, Medium::HGlobal).unwrap(), expected);
                // SAFETY: get returned an owned medium; release exactly once.
                unsafe { ReleaseStgMedium(&mut value) };
            }
            assert_eq!(opens.load(Ordering::Relaxed), 3);
        });
    }
    #[test]
    fn concealed_foreign_image_retains_history_exclusion() {
        use crate::content::url::tests::source;
        super::super::tests::sta(|| {
            let mut source = source(
                ClipPlatform::Mac,
                &[
                    ("public.png", crate::dnd::preview::asymmetric_png()),
                    ("org.nspasteboard.ConcealedType", vec![]),
                ],
            );
            source.inventory.items[0].representations[0].standard = Some(StandardFormat::Png);
            source.inventory.items[0].representations[1].standard = Some(StandardFormat::Privacy);
            let target = build(NativeSpec {
                inventory: source.inventory(),
                contents: Arc::new(source),
                files: vec![],
                file_contents: None,
                sensitivity: crate::Sensitivity::Concealed,
            })
            .unwrap();
            let privacy = super::super::super::formats();
            for cf in [privacy.exclude_monitor, privacy.can_include_history] {
                let f = target.formats().into_iter().find(|f| f.cfFormat as u32 == cf).unwrap();
                let mut value = target
                    .get(&f, || super::diagnostics::Publication::new().observe(None))
                    .unwrap();
                assert_eq!(medium::serialize(&value, Medium::HGlobal).unwrap(), [0; 4]);
                // SAFETY: this test owns the returned medium.
                unsafe { ReleaseStgMedium(&mut value) };
            }
        });
    }
    #[test]
    fn drag_native_formats_render_lazily_once_and_return_independent_media() {
        super::super::tests::sta(|| {
            let (spec, opens) = chrome_native(std::time::Duration::ZERO);
            let target = build_drag(spec).unwrap();
            assert_eq!(
                opens.load(std::sync::atomic::Ordering::Relaxed),
                0,
                "drag start must not read content"
            );
            for format in target.formats() {
                let mut expected = None;
                for _ in 0..3 {
                    let mut value = target
                        .get(&format, || diagnostics::Publication::new().observe(Some(false)))
                        .unwrap();
                    let bytes = medium::serialize(&value, Medium::HGlobal).unwrap();
                    if let Some(expected) = &expected {
                        assert_eq!(&bytes, expected);
                    } else {
                        expected = Some(bytes);
                    }
                    // SAFETY: independent media returned by GetData are released exactly once.
                    unsafe {
                        ReleaseStgMedium(&mut value);
                    }
                }
            }
            assert_eq!(
                opens.load(std::sync::atomic::Ordering::Relaxed),
                target.formats().len(),
                "hover must reuse the rendered format instead of reopening content on every move"
            );
        });
    }
    #[test]
    fn successful_drag_fallback_does_not_retry_an_unavailable_preferred_representation_per_move() {
        super::super::tests::sta(|| {
            let (mut spec, opens) = chrome_native(std::time::Duration::ZERO);
            let mut missing = spec.inventory.items[0].representations[0].clone();
            missing.id = RepresentationId(99);
            spec.inventory.items[0].representations.insert(0, missing);
            let target = build_drag(spec).unwrap();
            let format = target.formats().into_iter().find(|f| f.cfFormat == 13).unwrap();
            for _ in 0..3 {
                let mut value = target
                    .get(&format, || diagnostics::Publication::new().observe(Some(false)))
                    .unwrap();
                // SAFETY: each successful GetData returned an independent owned medium.
                unsafe {
                    ReleaseStgMedium(&mut value);
                }
            }
            assert_eq!(
                opens.load(std::sync::atomic::Ordering::Relaxed),
                2,
                "once a native format renders successfully, hovering must not retry earlier failed candidates"
            );
        });
    }
    #[test]
    fn drag_render_cache_retries_failures_and_does_not_apply_to_clipboard_objects() {
        struct Retry {
            inner: Arc<dyn Provider>,
            first: std::sync::atomic::AtomicBool,
        }
        impl Provider for Retry {
            fn inventory(&self) -> Inventory {
                self.inner.inventory()
            }
            fn translator(&self) -> Arc<dyn Translator> {
                self.inner.translator()
            }
            fn open(&self, id: RepresentationId) -> io::Result<crate::FileReader> {
                if self.first.swap(false, std::sync::atomic::Ordering::Relaxed) {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                self.inner.open(id)
            }
        }
        super::super::tests::sta(|| {
            for drag in [false, true] {
                let (mut spec, opens) = chrome_native(std::time::Duration::ZERO);
                spec.contents = Arc::new(Retry {
                    inner: spec.contents,
                    first: std::sync::atomic::AtomicBool::new(true),
                });
                let target = if drag { build_drag(spec) } else { build(spec) }.unwrap();
                let format = target.formats().into_iter().find(|f| f.cfFormat == 13).unwrap();
                assert!(
                    target
                        .get(&format, || diagnostics::Publication::new().observe(Some(false)))
                        .is_err()
                );
                for _ in 0..2 {
                    let mut medium = target
                        .get(&format, || diagnostics::Publication::new().observe(Some(false)))
                        .unwrap();
                    // SAFETY: this successful GetData returned one owned medium.
                    unsafe {
                        ReleaseStgMedium(&mut medium);
                    }
                }
                assert_eq!(
                    opens.load(std::sync::atomic::Ordering::Relaxed),
                    if drag { 1 } else { 2 }
                );
            }
        });
    }
    #[test]
    fn mac_link_projection_publishes_unicode_ansi_mozilla_title_and_text_in_ole_object() {
        use content::url::tests::{Projected, source, wide_bytes};
        std::thread::spawn(|| {
            // SAFETY: private STA and IDataObjects; never touches the desktop clipboard.
            unsafe {
                windows::Win32::System::Ole::OleInitialize(None).unwrap();
            }
            for has_title in [false, true] {
                let mut entries = vec![("public.url", b"https://example.invalid/".to_vec())];
                if has_title {
                    entries.push(("public.url-name", "A link 猫".as_bytes().to_vec()));
                }
                let source = source(ClipPlatform::Mac, &entries);
                let target = build(NativeSpec {
                    inventory: source.inventory(),
                    contents: Arc::new(Projected(source, ClipPlatform::Windows)),
                    files: vec![],
                    file_contents: None,
                    sensitivity: crate::Sensitivity::Normal,
                })
                .unwrap();
                let formats = target.formats();
                assert_eq!(formats.len(), if has_title { 5 } else { 3 });
                for (format_name, expected) in [
                    ("UniformResourceLocatorW", wide_bytes("https://example.invalid/")),
                    ("UniformResourceLocator", b"https://example.invalid/\0".to_vec()),
                    ("CF_UNICODETEXT", wide_bytes("https://example.invalid/")),
                ] {
                    let cf = if format_name == "CF_UNICODETEXT" {
                        13
                    } else {
                        format_id(&NativeFormat::WindowsRegistered(format_name.into())).unwrap()
                    };
                    let format = formats.iter().find(|f| f.cfFormat == cf).unwrap();
                    let mut medium = target
                        .get(format, || super::diagnostics::Publication::new().observe(Some(false)))
                        .unwrap();
                    assert_eq!(medium::serialize(&medium, Medium::HGlobal).unwrap(), expected);
                    // SAFETY: release the single owned GetData medium.
                    unsafe {
                        ReleaseStgMedium(&mut medium);
                    }
                }
                if has_title {
                    let cf = format_id(&NativeFormat::WindowsRegistered("text/x-moz-url".into())).unwrap();
                    let format = formats.iter().find(|f| f.cfFormat == cf).unwrap();
                    let mut medium = target
                        .get(format, || super::diagnostics::Publication::new().observe(Some(false)))
                        .unwrap();
                    assert_eq!(
                        medium::serialize(&medium, Medium::HGlobal).unwrap(),
                        wide_bytes("https://example.invalid/\nA link 猫")
                    );
                    // SAFETY: release the single owned GetData medium.
                    unsafe {
                        ReleaseStgMedium(&mut medium);
                    }
                }
            }
            // SAFETY: all private apartment objects have been released.
            unsafe {
                windows::Win32::System::Ole::OleUninitialize();
            }
        })
        .join()
        .unwrap();
    }
    #[test]
    fn projected_link_keeps_existing_text_in_either_native_format_order() {
        use content::url::tests::{Projected, source, wide_bytes};
        std::thread::spawn(|| {
            // SAFETY: isolated private STA; no system clipboard publication.
            unsafe {
                windows::Win32::System::Ole::OleInitialize(None).unwrap();
            }
            for url_first in [false, true] {
                let mut entries = vec![
                    ("public.url", b"https://example.invalid/".to_vec()),
                    ("public.utf8-plain-text", b"Own text".to_vec()),
                ];
                if !url_first {
                    entries.reverse();
                }
                let source = source(ClipPlatform::Mac, &entries);
                let target = build(NativeSpec {
                    inventory: source.inventory(),
                    contents: Arc::new(Projected(source, ClipPlatform::Windows)),
                    files: vec![],
                    file_contents: None,
                    sensitivity: crate::Sensitivity::Normal,
                })
                .unwrap();
                let formats = target.formats();
                assert_eq!(formats.iter().filter(|f| f.cfFormat == 13).count(), 1);
                let mut medium = target
                    .get(formats.iter().find(|f| f.cfFormat == 13).unwrap(), || {
                        super::diagnostics::Publication::new().observe(Some(false))
                    })
                    .unwrap();
                assert_eq!(
                    medium::serialize(&medium, Medium::HGlobal).unwrap(),
                    wide_bytes("Own text")
                );
                // SAFETY: release the one owned GetData medium.
                unsafe {
                    ReleaseStgMedium(&mut medium);
                }
            }
            // SAFETY: every private COM object has been released.
            unsafe {
                windows::Win32::System::Ole::OleUninitialize();
            }
        })
        .join()
        .unwrap();
    }
    #[test]
    fn native_file_protocol_slots_and_repeated_plain_formats_keep_source_order() {
        std::thread::spawn(|| {
            // SAFETY: isolated STA, no clipboard publication or desktop input.
            unsafe {
                windows::Win32::System::Ole::OleInitialize(None).unwrap();
            }
            struct NoFiles;
            impl crate::FileContents for NoFiles {
                fn open(&self, _: usize) -> io::Result<crate::FileReader> {
                    unreachable!()
                }
            }
            for descriptor in ["FileGroupDescriptorW", "FileGroupDescriptor"] {
                let offered = [
                    "Oink.Order.A",
                    descriptor,
                    "Oink.Order.B",
                    "FileContents",
                    "Oink.Order.A",
                ];
                let representations = offered
                    .iter()
                    .enumerate()
                    .map(|(i, name)| Representation {
                        id: RepresentationId(i as u32),
                        format: NativeFormat::WindowsRegistered((*name).into()),
                        medium: if *name == "FileContents" {
                            Medium::Stream
                        } else {
                            Medium::HGlobal
                        },
                        aspect: DVASPECT_CONTENT.0,
                        index: -1,
                        standard: None,
                        data: if *name == "FileContents" || *name == descriptor {
                            RepresentationData::File(NodeId(1))
                        } else {
                            RepresentationData::Inline(vec![i as u8])
                        },
                    })
                    .collect();
                let inventory = Inventory {
                    id: OfferId {
                        clip: ClipId {
                            origin: DeviceId([1; 32]),
                            seq: 1,
                        },
                        generation: 1,
                    },
                    platform: ClipPlatform::Windows,
                    items: vec![ContentItem {
                        virtual_files: false,
                        id: ItemId(0),
                        file: Some(NodeId(1)),
                        representations,
                    }],
                    roots: vec![],
                };
                let root = tempfile::tempdir().unwrap();
                let batch = Batch::create(root.path(), StoreKind::SourceSnapshot, BatchId::random().unwrap()).unwrap();
                let snapshot =
                    Snapshot::from_parts(inventory.clone(), batch, Arc::new(super::super::WindowsTranslator)).unwrap();
                let target = build(NativeSpec {
                    inventory,
                    contents: snapshot,
                    files: vec![],
                    file_contents: None,
                    sensitivity: crate::Sensitivity::Normal,
                })
                .unwrap();
                let formats = super::super::super::formats();
                let spec = vfile::Spec {
                    cloud: None,
                    descriptors: super::super::super::files::descriptors(&[]),
                    fixed: vec![],
                    contents: Arc::new(NoFiles),
                    cf_descriptor: formats.file_descriptor,
                    cf_contents: formats.file_contents,
                };
                let (data, _) = vfile::build_inner(spec, true, Some(target));
                // SAFETY: this STA owns the object and output buffers.
                let actual = unsafe {
                    let enumerator = data.EnumFormatEtc(DATADIR_GET.0 as u32).unwrap();
                    let mut entries = [FORMATETC::default(); 16];
                    let mut count = 0;
                    let _ = enumerator.Next(&mut entries, Some(&mut count));
                    entries[..count as usize]
                        .iter()
                        .map(|entry| name(entry.cfFormat).unwrap())
                        .collect::<Vec<_>>()
                };
                assert_eq!(
                    actual,
                    offered
                        .iter()
                        .map(|name| NativeFormat::WindowsRegistered((*name).into()))
                        .collect::<Vec<_>>()
                );
                drop(data);
            }
            // SAFETY: matches successful STA initialization above.
            unsafe {
                windows::Win32::System::Ole::OleUninitialize();
            }
        })
        .join()
        .unwrap();
    }
    #[test]
    fn failed_native_reads_correlate_stage_and_current_or_replaced_object() {
        use super::super::diagnostics::ObjectState;
        use std::io::Write;
        use std::sync::Mutex;
        #[derive(Clone)]
        struct Capture(Arc<Mutex<Vec<u8>>>);
        impl Write for Capture {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        struct Failing {
            inventory: Inventory,
            stage: u8,
        }
        impl Provider for Failing {
            fn inventory(&self) -> Inventory {
                self.inventory.clone()
            }
            fn translator(&self) -> Arc<dyn Translator> {
                unreachable!()
            }
            fn open(&self, _: RepresentationId) -> io::Result<crate::FileReader> {
                struct FailedReader;
                impl io::Read for FailedReader {
                    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                        // read_to_end retries Interrupted. Use a terminal read
                        // failure here; Superseded is exercised at open below.
                        Err(content::unavailable(Unavailable::ReadFailed))
                    }
                }
                if self.stage == 1 {
                    Err(content::unavailable(Unavailable::Superseded))
                } else {
                    Ok(Box::new(FailedReader))
                }
            }
        }
        let inventory = Inventory {
            id: OfferId {
                clip: ClipId {
                    origin: DeviceId([7; 32]),
                    seq: 8,
                },
                generation: 9,
            },
            platform: ClipPlatform::Windows,
            items: vec![ContentItem {
                virtual_files: false,
                id: ItemId(0),
                file: None,
                representations: vec![Representation {
                    id: RepresentationId(10),
                    format: NativeFormat::WindowsPredefined(13),
                    medium: Medium::HGlobal,
                    aspect: DVASPECT_CONTENT.0,
                    index: -1,
                    standard: Some(StandardFormat::Text),
                    data: RepresentationData::Reader {
                        size: ContentSize::Unknown,
                    },
                }],
            }],
            roots: vec![],
        };
        for (stage, end_state) in [
            (1, ObjectState::Current),
            (1, ObjectState::Replaced),
            (2, ObjectState::Replaced),
        ] {
            let make_target = |inventory: Inventory| {
                build(NativeSpec {
                    inventory: inventory.clone(),
                    contents: Arc::new(Failing { inventory, stage }),
                    files: vec![],
                    file_contents: None,
                    sensitivity: crate::Sensitivity::Normal,
                })
                .unwrap()
            };
            let target = make_target(inventory.clone());
            let captured = Capture(Arc::new(Mutex::new(Vec::new())));
            let writer = captured.clone();
            let subscriber = tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_writer(move || writer.clone())
                .finish();
            // tracing-core's single-dispatch fast path computes new callsite
            // interest using the registering thread's default subscriber. A
            // parallel test without this scoped subscriber can therefore cache
            // this WARN as never enabled. Keep two registered dispatches alive
            // so interest is computed across subscribers, while capture stays
            // local to this thread. Dispatch::none() does not register itself.
            let _uncaptured = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::new());
            let calls = std::cell::Cell::new(0);
            tracing::subscriber::with_default(subscriber, || {
                let error = target
                    .get(&target.formats()[0], || {
                        let before = calls.get() == 0;
                        calls.set(calls.get() + 1);
                        if !before {
                            // Force a neighbouring test's first use of the WARN
                            // callsite after this read's INFO boundaries, before
                            // this thread emits its own failure diagnostic.
                            std::thread::scope(|scope| {
                                scope
                                    .spawn(|| {
                                        let neighbour = make_target(inventory.clone());
                                        assert_eq!(
                                            neighbour
                                                .get(&neighbour.formats()[0], || Observation {
                                                    object: 0,
                                                    replacement: 0,
                                                    state: ObjectState::Current,
                                                })
                                                .err()
                                                .unwrap()
                                                .code(),
                                            STG_E_READFAULT
                                        );
                                    })
                                    .join()
                                    .unwrap();
                            });
                        }
                        Observation {
                            object: 7,
                            replacement: if before || end_state == ObjectState::Current {
                                0
                            } else {
                                11
                            },
                            state: if before { ObjectState::Current } else { end_state },
                        }
                    })
                    .err()
                    .unwrap();
                assert_eq!(error.code(), STG_E_READFAULT);
            });
            assert_eq!(calls.get(), 2);
            let log = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
            assert!(
                !log.contains("clipboard_object=0"),
                "captured neighbouring thread: {log}"
            );
            for field in [
                "WARN",
                "clipboard_object=7",
                "clipboard_offer=8",
                "clipboard_generation=9",
                "clipboard_representation=10",
                "clipboard_hresult_class=1",
                "clipboard_state_begin=2",
            ] {
                assert!(log.contains(field), "missing {field}: {log}");
            }
            assert!(log.contains(&format!("clipboard_reason={}", if stage == 1 { 3 } else { 4 })));
            assert!(log.contains(&format!("clipboard_stage={stage}")));
            assert!(log.contains(&format!("clipboard_state={}", end_state as u8)));
            assert!(log.contains(if end_state == ObjectState::Current {
                "clipboard_replacement=0"
            } else {
                "clipboard_replacement=11"
            }));
        }
    }

    #[test]
    fn native_snapshot_republishes_order_and_private_bytes_after_source_release() {
        std::thread::spawn(|| {
            // SAFETY: isolated COM apartment; never publishes to the desktop clipboard.
            unsafe { windows::Win32::System::Ole::OleInitialize(None).unwrap() };
            struct NoFiles;
            impl crate::FileContents for NoFiles {
                fn open(&self, _: usize) -> io::Result<crate::FileReader> {
                    unreachable!()
                }
            }
            let private = NativeFormat::WindowsRegistered("Oink.NativeSnapshot.UnitTest".into());
            let cf = format_id(&private).unwrap();
            let formats = super::super::super::formats();
            let spec = vfile::Spec {
                cloud: None,
                descriptors: super::super::super::files::descriptors(&[]),
                fixed: vec![(cf as u32, vec![0, 255, 0, 128]), (13, vec![0x41, 0, 0, 0])],
                contents: Arc::new(NoFiles),
                cf_descriptor: formats.file_descriptor,
                cf_contents: formats.file_contents,
            };
            let (source, _) = vfile::build(spec, false);
            let dir = tempfile::tempdir().unwrap();
            let id = OfferId {
                clip: ClipId {
                    origin: DeviceId([7; 32]),
                    seq: 7,
                },
                generation: 7,
            };
            let snapshot = super::super::snapshot(&source, dir.path(), id).unwrap();
            let inventory = snapshot.inventory();
            drop(source);
            let target = build(NativeSpec {
                inventory: inventory.clone(),
                contents: snapshot,
                files: Vec::new(),
                file_contents: None,
                sensitivity: crate::Sensitivity::Normal,
            })
            .unwrap();
            let republished = target.formats();
            assert_eq!(
                republished
                    .iter()
                    .map(|f| name(f.cfFormat).unwrap())
                    .collect::<Vec<_>>(),
                inventory
                    .wanted(ClipPlatform::Windows)
                    .map(|r| r.format.clone())
                    .chain([1, 7, 16].map(NativeFormat::WindowsPredefined))
                    .collect::<Vec<_>>()
            );
            for (format, expected) in [(cf, vec![0, 255, 0, 128]), (13, vec![0x41, 0, 0, 0])] {
                let f = republished.iter().find(|f| f.cfFormat == format).unwrap();
                let mut value = target
                    .get(f, || super::diagnostics::Publication::new().observe(Some(false)))
                    .unwrap();
                assert_eq!(medium::serialize(&value, Medium::HGlobal).unwrap(), expected);
                // SAFETY: get returned this owned medium; release exactly once.
                unsafe { ReleaseStgMedium(&mut value) };
            }
            drop(target);
            // SAFETY: all apartment objects have been released.
            unsafe { windows::Win32::System::Ole::OleUninitialize() };
        })
        .join()
        .unwrap();
    }
    #[test]
    fn serialized_file_medium_owns_only_its_temporary_file_until_native_release() {
        std::thread::spawn(|| {
            // SAFETY: isolated STA, no clipboard publication or desktop input.
            unsafe {
                windows::Win32::System::Ole::OleInitialize(None).unwrap();
            }
            let mut medium = file_medium(b"file medium").unwrap();
            // SAFETY: this successful TYMED_FILE result owns a NUL-terminated filename.
            let path = std::path::PathBuf::from(unsafe { medium.u.lpszFileName.to_string().unwrap() });
            assert!(path.exists());
            assert_eq!(
                super::super::medium::serialize(&medium, Medium::File).unwrap(),
                b"file medium"
            );
            // SAFETY: one owned STGMEDIUM; its IUnknown deletes the temporary file.
            unsafe {
                ReleaseStgMedium(&mut medium);
            }
            assert!(!path.exists());
            // SAFETY: matches successful initialization on this isolated thread.
            unsafe {
                windows::Win32::System::Ole::OleUninitialize();
            }
        })
        .join()
        .unwrap();
    }
}

#[cfg(test)]
mod addition_tests {
    use super::*;
    #[test]
    fn approved_legacy_text_is_exact_and_locale_is_present() {
        assert_eq!(legacy_text("plain\ntext", 1, None).unwrap(), b"plain\r\ntext\0");
        assert_eq!(legacy_text("plain\ntext", 7, None).unwrap(), b"plain\r\ntext\0");
        assert_eq!(legacy_text("", 1, None).unwrap(), [0]);
        assert_eq!(legacy_text("", 16, None).unwrap().len(), 4);
        assert_eq!(legacy_text("é", 1, Some(0x0409)).unwrap(), [0xe9, 0]);
        assert!(legacy_text("猫", 1, Some(0x0409)).is_err());
        assert!(legacy_text("a\0b", 1, None).is_err());
        // An unsupported scalar may fail, but may never turn into '?' or a best-fit character.
        for format in [1, 7] {
            if let Ok(bytes) = legacy_text("\u{1f984}", format, None) {
                assert!(!bytes.contains(&b'?'));
            }
        }
    }
}
