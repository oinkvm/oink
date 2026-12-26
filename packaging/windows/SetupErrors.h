#pragma once

namespace setup {
struct Message {
    const wchar_t* zh;
    const wchar_t* zh_hant;
    const wchar_t* en;
    const wchar_t* ja;
    const wchar_t* ko;
    const wchar_t* pt_br;
};

inline constexpr Message messages[] = {
    {L"有其它安装程序在运行，请关闭另一个安装程序或重启计算机后重试",
     L"有其他安裝程式正在執行，請關閉其他安裝程式或重新啟動電腦後再試。",
     L"Another installer is running. Close it or restart your computer, then try again.",
     L"別のインストーラーが実行中です。そちらを終了するか、コンピューターを再起動してからもう一度お試しください。",
     L"다른 설치 프로그램이 실행 중입니다. 해당 프로그램을 닫거나 컴퓨터를 다시 시작한 후 다시 시도하세요.",
     L"Outro instalador está em execução. Feche-o ou reinicie o computador e tente novamente."},
    {L"安装失败，请重启计算机后重试。如仍出现此提示，请下载清理工具运行后重试。",
     L"安裝失敗，請重新啟動電腦後再試。若仍出現此訊息，請下載並執行清理工具後再試。",
     L"Installation failed. Restart your computer and try again. If this message appears again, download and run the cleanup tool, then retry.",
     L"インストールに失敗しました。コンピューターを再起動してからもう一度お試しください。再びこのメッセージが表示された場合は、クリーンアップツールをダウンロードして実行し、再度お試しください。",
     L"설치에 실패했습니다. 컴퓨터를 다시 시작한 후 다시 시도하세요. 이 메시지가 다시 나타나면 정리 도구를 다운로드하여 실행한 후 다시 시도하세요.",
     L"A instalação falhou. Reinicie o computador e tente novamente. Se a mensagem voltar a aparecer, baixe e execute a ferramenta de limpeza e tente de novo."},
    {L"“{path}”的权限过于宽松，可能导致恶意程序借助 Oink 获得管理员权限。确认安装吗？",
     L"「{path}」的權限過於寬鬆，惡意程式可能藉由 Oink 取得系統管理員權限。確定要安裝嗎？",
     L"“{path}” grants too much access. Malicious software could use Oink to gain administrator privileges. Continue with installation?",
     L"「{path}」のアクセス許可が広すぎるため、悪意のあるプログラムが Oink を利用して管理者権限を取得するおそれがあります。インストールを続けますか？",
     L"“{path}”의 접근 권한이 너무 넓게 설정되어 있어 악성 프로그램이 Oink를 통해 관리자 권한을 얻을 수 있습니다. 설치를 계속하시겠습니까?",
     L"As permissões de “{path}” são amplas demais. Programas mal-intencionados podem usar o Oink para obter privilégios de administrador. Deseja continuar a instalação?"},
    {L"“{path}”已被重定向到其他位置，Oink 无法安装。请先取消重定向。",
     L"「{path}」已重新導向至其他位置，無法安裝 Oink。請先取消重新導向。",
     L"“{path}” is redirected to another location. Oink cannot be installed until you remove the redirection.",
     L"「{path}」が別の場所にリダイレクトされているため、Oink をインストールできません。先にリダイレクトを解除してください。",
     L"“{path}”이(가) 다른 위치로 리디렉션되어 Oink를 설치할 수 없습니다. 먼저 리디렉션을 해제하세요.",
     L"“{path}” foi redirecionado para outro local. Não é possível instalar o Oink. Desfaça o redirecionamento primeiro."},
    {L"无法读取安装包，请将安装包复制到本机后重试",
     L"無法讀取安裝檔，請將安裝檔複製到這台電腦後再試。",
     L"Setup can't read the installer package. Copy it to this computer and try again.",
     L"インストールパッケージを読み取れません。このコンピューターにコピーしてからもう一度お試しください。",
     L"설치 패키지를 읽을 수 없습니다. 설치 패키지를 이 컴퓨터로 복사한 후 다시 시도하세요.",
     L"Não foi possível ler o pacote de instalação. Copie-o para este computador e tente novamente."},
};

// Both authorization errors are reachable only with a held maintenance lock.
inline constexpr int message(int code, bool redirected) {
    if (redirected) return 4;
    if ((code >= 13 && code <= 16) || code == 24) return 5;
    return code == 6 || code == 35 || code == 36 || code == 37 ? 1 : 2;
}

// Keep the original, numbered diagnostic for support, independently of UI text.
inline const wchar_t* reason(int code) {
    switch (code) {
    case 1: return L"Setup could not read the target directory.";
    case 2: return L"Oink must be installed in its own folder under Program Files.";
    case 3: return L"Setup could not locate the Windows Program Files directory.";
    case 4: return L"The Oink installation directory is inaccessible or has unsafe permissions.";
    case 5: return L"The Oink update directory is inaccessible, redirected, or has unsafe permissions.";
    case 6: return L"The Oink maintenance lock is in use. Wait for the current operation to finish, then try again. If you still can't continue, restart Windows and try again.";
    case 8: return L"Setup could not close a remaining Oink process. See the installer log.";
    case 9: return L"Setup could not connect to Windows Service Control Manager.";
    case 10: return L"The OinkInput service points to an executable outside the expected installation path.";
    case 13: return L"The active installer database does not have the expected Oink product code.";
    case 14: return L"Setup could not open the source file for this Oink package.";
    case 15: return L"The Oink package source has a different product code from the active installer database.";
    case 16: return L"Setup could not calculate the checksum of this Oink package.";
    case 17: return L"Setup could not query the installed Oink versions.";
    case 18: return L"Windows lists several old Oink versions. Setup cannot continue. Download OinkCleanup.exe from Releases, choose “Keep this computer’s identity, pairings, and settings”, then clean up and reinstall.";
    case 19: return L"Setup could not pass this Oink package's verification data to Windows Installer.";
    case 20: return L"Setup could not open the OinkInput service.";
    case 21: return L"Setup could not read the OinkInput service configuration.";
    case 22: return L"The OinkInput service has an unexpected service type.";
    case 23: return L"The OinkInput service is not configured to use the LocalSystem account.";
    case 24: return L"The Oink package could not be verified again. The file may have moved or changed.";
    case 26: return L"Setup cannot safely access the parent directory. The folder may have unsafe permissions or be redirected. Oink will not change system folder permissions. Ask an administrator to restore the default permissions or remove the redirection, then try again.";
    case 27: return L"Setup could not enable the Windows privileges needed to recover the Oink directory.";
    case 28: return L"Setup could not open or safely verify the Oink maintenance lock file.";
    case 29: return L"Setup could not restore Oink file permissions. See the installer log for the path.";
    case 30: return L"Setup could not remove obsolete Oink update tasks. See the installer log.";
    case 31: return L"Setup could not remove obsolete Oink update files. See the installer log.";
    case 32: return L"Setup could not inspect or close an old Oink update process. See the installer log.";
    case 33: return L"The Oink installation directory contains redirected or unverifiable files. See the installer log.";
    case 34: return L"Setup could not configure crash recovery for OinkInput. See the installer log.";
    case 35: return L"An old Oink update process is still running. Wait for it to exit, then try again.";
    case 36: return L"The Oink update authorization file is unreadable or malformed. See the installer log.";
    case 37: return L"The Oink update authorization does not match this package or the version being removed.";
    case 38: return L"The pending Oink update record remains or could not be verified.";
    case 39: return L"The previous Oink update authorization remains or could not be verified.";
    case 40: return L"Setup could not pause Oink startup during the upgrade. See the installer log.";
    case 41: return L"Setup could not verify the Oink program files during the upgrade. See the installer log.";
    case 42: return L"Setup could not save the crash recovery settings for OinkInput. See the installer log.";
    case 46: return L"Setup could not prepare Oink to recover after power loss. Installation did not continue. See the installer log.";
    case 47: return L"The previous update is unfinished. Recovery files were kept. Restart Windows and run setup again.";
    case 48: return L"Windows is removing the Oink service. Restart your PC and run the installer again.";
    case 49: return L"Setup could not confirm that this service belongs to Oink. To protect other programs, setup stopped without deleting it. Contact your administrator.";
    case 50: return L"The OinkInput service is still running, but its configuration is missing or damaged. Restart Windows and run the installer again.";
    default: return L"Unknown setup refusal.";
    }
}
}
