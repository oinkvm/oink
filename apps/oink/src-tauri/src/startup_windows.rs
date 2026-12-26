use oink_agent::config::UiLanguage;
use windows::{
    Data::Xml::Dom::XmlDocument,
    Foundation::DateTime,
    UI::Notifications::{
        NotificationSetting, ScheduledToastNotification, ToastNotification, ToastNotificationManager, ToastNotifier,
    },
    Win32::Foundation::ERROR_NOT_FOUND,
    Win32::System::{
        SystemInformation::GetSystemTimePreciseAsFileTime,
        WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    },
    core::{HRESULT, HSTRING},
};

pub fn exit_for_servicing() -> bool {
    use oink_winsvc::startup_gate;

    if !observe(startup_gate::switching(), "worker") && !observe(startup_gate::msi_switching(), "MSI") {
        return false;
    }
    // A frozen MSI still requires the install tree to be quiescent. While
    // replacing images, render the recovery status in the existing Windows
    // notification without keeping an installed Oink image mapped.
    let recovering = observe(
        startup_gate::boot_recovery().map(|value| value.is_some()),
        "MSI boot recovery",
    );
    if let Err(error) = notify(recovering) {
        oink_agent::logs::init_ui();
        tracing::warn!(%error, "could not show the Windows update notification");
    }
    true
}

fn observe(result: std::io::Result<bool>, holder: &str) -> bool {
    match result {
        Ok(active) => active,
        Err(error) => {
            oink_agent::logs::init_ui();
            tracing::warn!(%error, holder, "could not inspect the Windows maintenance launch gate");
            false
        }
    }
}

fn notify(recovering: bool) -> windows::core::Result<()> {
    // SAFETY: initialize WinRT on this thread and balance every successful call.
    unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: dropped on the thread that successfully initialized WinRT.
            unsafe { RoUninitialize() };
        }
    }
    let _apartment = Apartment;
    let language = crate::system_locale::startup_language();
    let message = if recovering {
        match language {
            UiLanguage::SimplifiedChinese => "正在完成上次的安装或卸载…",
            UiLanguage::TraditionalChinese => "正在完成上次的安裝或解除安裝…",
            UiLanguage::Japanese => "前回のインストールまたはアンインストールを完了しています…",
            UiLanguage::Korean => "이전 설치 또는 제거를 완료하고 있습니다…",
            UiLanguage::BrazilianPortuguese => "Concluindo a instalação ou desinstalação anterior…",
            UiLanguage::Auto | UiLanguage::English => "Finishing the previous installation or uninstall…",
        }
    } else {
        match language {
            UiLanguage::SimplifiedChinese => "Oink 正在更新，请稍候",
            UiLanguage::TraditionalChinese => "Oink 正在更新，請稍候",
            UiLanguage::Japanese => "Oink を更新しています。しばらくお待ちください",
            UiLanguage::Korean => "Oink를 업데이트하고 있습니다. 잠시 기다려 주세요",
            UiLanguage::BrazilianPortuguese => "O Oink está sendo atualizado. Aguarde",
            UiLanguage::Auto | UiLanguage::English => "Oink is updating. Please wait",
        }
    };
    let xml = XmlDocument::new()?;
    xml.LoadXml(&HSTRING::from(format!(
        "<toast><visual><binding template=\"ToastGeneric\"><text>{message}</text></binding></visual></toast>"
    )))?;
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from("com.hachiwii.oink.ui"))?;
    let tag = HSTRING::from("oink-update");
    let group = HSTRING::from("update");
    // On Win10 22H2, Setting returns ERROR_NOT_FOUND until the first Show
    // registers the desktop AUMID with WPN. WPN drops scheduled toasts before
    // registration (event 2111). After registration, the platform can present a
    // scheduled toast after this process exits. Sending both can restart the
    // banner animation even with the same tag/group (w38-startup evidence,
    // vm-toast-diagnose-combo-cold-en-2, frames 0012–0014).
    match notifier.Setting() {
        Ok(NotificationSetting::Enabled) => schedule_update(&notifier, &xml, &tag, &group),
        Ok(_) => Ok(()),
        Err(error) if error.code() == HRESULT::from_win32(ERROR_NOT_FOUND.0) => {
            let toast = ToastNotification::CreateToastNotification(&xml)?;
            toast.SetTag(&tag)?;
            toast.SetGroup(&group)?;
            notifier.Show(&toast)
        }
        Err(error) => Err(error),
    }
}

fn schedule_update(
    notifier: &ToastNotifier,
    xml: &XmlDocument,
    tag: &HSTRING,
    group: &HSTRING,
) -> windows::core::Result<()> {
    let pending = notifier.GetScheduledToastNotifications()?;
    for index in 0..pending.Size()? {
        let item = pending.GetAt(index)?;
        if &item.Tag()? == tag && &item.Group()? == group {
            notifier.RemoveFromSchedule(&item)?;
        }
    }
    // DateTime and FILETIME both count 100 ns ticks from the same UTC epoch.
    // Win10 22H2 sometimes rejected a 1 ms delivery timestamp with E_INVALIDARG.
    // The next tested offset is 10 ms; only WPN waits for that delivery time.
    // SAFETY: GetSystemTimePreciseAsFileTime returns the current time by value.
    let now = unsafe { GetSystemTimePreciseAsFileTime() };
    let ticks = (i64::from(now.dwHighDateTime) << 32) | i64::from(now.dwLowDateTime);
    let delivery = DateTime {
        UniversalTime: ticks + 100_000,
    };
    let item = ScheduledToastNotification::CreateScheduledToastNotification(xml, delivery)?;
    item.SetTag(tag)?;
    item.SetGroup(group)?;
    notifier.AddToSchedule(&item)
}
