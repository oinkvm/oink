//! The only names a crash report may carry. Module and exception names are
//! constants of this file; a thread name has the form our own source gives it.
//! Anything else becomes `other`, both when it is recorded and when it is read back.
use serde::{Deserialize, Deserializer, Serialize, Serializer};

const OTHER: &str = "other";

macro_rules! listed {
    ($(#[$doc:meta])* $name:ident [$($label:literal),+ $(,)?]) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub struct $name(&'static str);
        impl $name {
            pub fn identify(name: &str) -> Self {
                Self([$($label),+].into_iter().find(|label| label.eq_ignore_ascii_case(name)).unwrap_or(OTHER))
            }
            pub fn as_str(self) -> &'static str {
                self.0
            }
            pub fn is_other(self) -> bool {
                self.0 == OTHER
            }
        }
        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.0)
            }
        }
        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                Ok(Self::identify(&String::deserialize(deserializer)?))
            }
        }
    };
}

listed!(
    /// A module of Windows or macOS. The caller has checked that it was loaded
    /// from a system directory.
    SystemModule [
        // Windows
        "ntdll.dll", "kernel32.dll", "kernelbase.dll", "user32.dll", "win32u.dll", "gdi32.dll", "gdi32full.dll",
        "advapi32.dll", "sechost.dll", "bcrypt.dll", "bcryptprimitives.dll", "crypt32.dll", "ucrtbase.dll",
        "msvcrt.dll", "msvcp_win.dll", "vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll", "combase.dll",
        "ole32.dll", "oleaut32.dll", "rpcrt4.dll", "clbcatq.dll", "shell32.dll", "shlwapi.dll", "shcore.dll",
        "windows.storage.dll", "propsys.dll", "comctl32.dll", "comdlg32.dll", "uxtheme.dll", "msctf.dll", "imm32.dll",
        "textinputframework.dll", "coremessaging.dll", "coreuicomponents.dll", "inputhost.dll", "wintypes.dll",
        "twinapi.appcore.dll", "windows.ui.dll", "uiautomationcore.dll", "oleacc.dll", "dwmapi.dll", "dcomp.dll",
        "dxgi.dll", "d3d11.dll", "d3d12.dll", "d2d1.dll", "dwrite.dll", "gdiplus.dll", "windowscodecs.dll",
        "cldapi.dll", "fltlib.dll", "audioses.dll", "mmdevapi.dll", "avrt.dll", "winmm.dll", "mfplat.dll",
        "ws2_32.dll", "mswsock.dll", "iphlpapi.dll", "dnsapi.dll", "winhttp.dll", "wininet.dll", "secur32.dll",
        "sspicli.dll", "schannel.dll", "setupapi.dll", "cfgmgr32.dll", "hid.dll", "powrprof.dll", "wtsapi32.dll",
        "dbghelp.dll", "version.dll", "ntmarta.dll", "profapi.dll", "userenv.dll",
        // macOS
        "dyld", "libdyld.dylib", "libobjc.A.dylib", "libdispatch.dylib", "libsystem_kernel.dylib",
        "libsystem_pthread.dylib", "libsystem_c.dylib", "libsystem_malloc.dylib", "libsystem_platform.dylib",
        "libsystem_trace.dylib", "libsystem_blocks.dylib", "libsystem_secinit.dylib", "libSystem.B.dylib",
        "libobjc-trampolines.dylib", "libsystem_info.dylib", "libsystem_notify.dylib",
        "libc++.1.dylib", "libc++abi.dylib", "libunwind.dylib", "libxpc.dylib", "libswiftCore.dylib",
        "libswift_Concurrency.dylib", "libswiftDispatch.dylib", "libsqlite3.dylib", "libnetwork.dylib",
        "CoreFoundation", "Foundation", "CFNetwork", "Network", "Security", "AppKit", "SwiftUI", "HIToolbox",
        "HIServices", "SkyLight", "CoreGraphics", "QuartzCore", "CoreText", "CoreImage", "ImageIO", "CoreVideo",
        "CoreMedia", "VideoToolbox", "Metal", "IOKit", "IOSurface", "CoreServices", "LaunchServices", "FSEvents",
        "Carbon", "CarbonCore", "AE", "CoreAudio", "AudioToolbox", "AudioToolboxCore", "AVFAudio", "caulk",
        "CoreBluetooth", "CoreWLAN", "SystemConfiguration", "ServiceManagement", "UserNotifications",
        "UniformTypeIdentifiers", "QuickLookThumbnailing", "FileProvider", "FileProviderDaemon", "ScreenCaptureKit",
        "MultitouchSupport", "WebKit", "WebCore", "JavaScriptCore", "libwebrtc.dylib", "ExtensionFoundation",
        "PlugInKit", "UIFoundation", "CoreUI", "AppIntents", "RunningBoardServices", "FrontBoardServices",
    ]
);

listed!(
    /// The name of an uncaught `NSException`.
    ExceptionName [
        "NSInvalidArgumentException", "NSRangeException", "NSInternalInconsistencyException", "NSGenericException",
        "NSMallocException", "NSUnknownKeyException", "NSObjectInaccessibleException",
        "NSObjectNotAvailableException", "NSDestinationInvalidException", "NSFileHandleOperationException",
        "NSPortTimeoutException", "NSInvalidSendPortException", "NSInvalidReceivePortException",
        "NSPortSendException", "NSPortReceiveException", "NSOldStyleException", "NSCharacterConversionException",
        "NSParseErrorException", "NSInvalidArchiveOperationException", "NSInvalidUnarchiveOperationException",
        "NSInconsistentArchiveException", "NSWindowServerCommunicationException", "NSPasteboardCommunicationException",
        "NSDraggingException", "NSAccessibilityException", "NSImageCacheException", "NSBadBitmapParametersException",
        "NSTextLayoutException", "CALayerInvalid", "CALayerInvalidGeometry",
    ]
);

/// The name one of our threads was given in our source. Every such name is a
/// literal; the ones with a number appended at run time become `other`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub struct ThreadName(String);
impl ThreadName {
    pub fn identify(name: &str) -> Self {
        let ours = match name {
            "main"
            | "tokio-rt-worker"
            | "tokio-runtime-worker"
            | "ipc-publication"
            | "promise-observer"
            | "microphone-install"
            | "microphone-plugin-install"
            | "microphone-status" => true,
            _ => name.strip_prefix("oink-").is_some_and(|rest| {
                (1..=40).contains(&rest.len()) && rest.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
            }),
        };
        Self(if ours { name } else { OTHER }.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl From<String> for ThreadName {
    fn from(name: String) -> Self {
        Self::identify(&name)
    }
}
impl From<ThreadName> for String {
    fn from(name: ThreadName) -> Self {
        name.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unlisted_names_become_other_when_recorded_and_when_read_back() {
        assert_eq!(SystemModule::identify("KERNELBASE.dll").as_str(), "kernelbase.dll");
        assert!(SystemModule::identify("poison.dll").is_other());
        assert_eq!(ExceptionName::identify("NSRangeException").as_str(), "NSRangeException");
        assert!(ExceptionName::identify("PoisonException").is_other());
        for name in ["main", "oink-dnd-read", "tokio-rt-worker"] {
            assert_eq!(ThreadName::identify(name).as_str(), name);
        }
        for name in [
            "",
            "oink-",
            "oink-update-session-7",
            "oink-Poison",
            "Poison's MacBook",
            "/poison",
        ] {
            assert_eq!(ThreadName::identify(name).as_str(), OTHER);
        }
        assert!(
            serde_json::from_str::<SystemModule>("\"poison.dll\"")
                .unwrap()
                .is_other()
        );
        assert!(serde_json::from_str::<ExceptionName>("\"/poison\"").unwrap().is_other());
        assert_eq!(
            serde_json::from_str::<ThreadName>("\"poison\"").unwrap().as_str(),
            OTHER
        );
        assert_eq!(
            serde_json::to_string(&SystemModule::identify("ntdll.dll")).unwrap(),
            "\"ntdll.dll\""
        );
    }
}
