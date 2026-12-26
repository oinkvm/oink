#include "cleanup.h"
#include <commctrl.h>
#include <shellapi.h>
#include <memory>
#include <thread>

namespace {
struct Words { const wchar_t* zh; const wchar_t* zh_hant; const wchar_t* en; const wchar_t* ja; const wchar_t* ko; const wchar_t* pt_br; };
constexpr Words words[] = {
    {L"Oink 清理工具", L"Oink 清理工具", L"Oink Cleanup", L"Oink クリーンアップ", L"Oink 정리 도구", L"Limpeza do Oink"},
    {L"请选择要保留的内容，然后确认清理。", L"請選擇要保留的內容，然後確認清理。", L"Choose what to keep, then confirm cleanup.", L"残す内容を選び、クリーンアップを確認してください。", L"보관할 항목을 선택한 후 정리를 확인하세요.", L"Escolha o que manter e confirme a limpeza."},
    {L"删除全部 Oink 数据", L"刪除全部 Oink 資料", L"Remove all Oink data", L"Oink のデータをすべて削除", L"Oink 데이터 모두 제거", L"Remover todos os dados do Oink"},
    {L"保留本机身份、配对和设置", L"保留本機身分、配對和設定", L"Keep this computer’s identity, pairings, and settings", L"この PC の識別情報、ペアリング、設定を保持", L"이 컴퓨터의 ID, 페어링 및 설정 유지", L"Manter a identidade, os emparelhamentos e as configurações deste computador"},
    {L"开始清理", L"開始清理", L"Start cleanup", L"クリーンアップを開始", L"정리 시작", L"Iniciar limpeza"},
    {L"取消", L"取消", L"Cancel", L"キャンセル", L"취소", L"Cancelar"},
    {L"正在处理 Oink…", L"正在處理 Oink…", L"Processing Oink…", L"Oink を処理中…", L"Oink 처리 중…", L"Processando o Oink…"},
    {L"Oink 清理已完成。", L"Oink 清理已完成。", L"Oink cleanup is complete.", L"Oink のクリーンアップが完了しました。", L"Oink 정리가 완료되었습니다.", L"A limpeza do Oink foi concluída."},
    {L"部分项目无法清理。请查看报告。", L"部分項目無法清理。請檢視報告。", L"Some items could not be removed. See the report.", L"削除できなかった項目があります。レポートを確認してください。", L"일부 항목을 제거하지 못했습니다. 보고서를 확인하세요.", L"Alguns itens não puderam ser removidos. Consulte o relatório."},
    {L"重启 Windows 后将完成以下项目。", L"重新啟動 Windows 後將完成以下項目。", L"Restart Windows to finish removing the scheduled items.", L"Windows を再起動すると、予約された項目の削除が完了します。", L"예약된 항목을 제거하려면 Windows를 다시 시작하세요.", L"Reinicie o Windows para concluir a remoção dos itens agendados."},
    {L"复制报告", L"複製報告", L"Copy report", L"レポートをコピー", L"보고서 복사", L"Copiar relatório"},
    {L"关闭", L"關閉", L"Close", L"閉じる", L"닫기", L"Fechar"},
    {L"仅检查。未清理 Oink。", L"僅檢查。未清理 Oink。", L"Scan only. Oink was left in place.", L"確認のみ。Oink は削除していません。", L"검사만 완료했습니다. Oink가 그대로 유지됩니다.", L"Somente verificação. O Oink não foi removido."},
    {L"未发现 Oink 项目。", L"未發現 Oink 項目。", L"No Oink items found.", L"Oink の項目は見つかりませんでした。", L"Oink 항목을 찾지 못했습니다.", L"Nenhum item do Oink encontrado."},
    {L"发现", L"發現", L"Found", L"検出", L"발견", L"Encontrado"},
    {L"已删除", L"已刪除", L"Removed", L"削除済み", L"제거됨", L"Removido"},
    {L"已保留", L"已保留", L"Kept", L"保持済み", L"유지됨", L"Mantido"},
    {L"重启后清理", L"重新啟動後清理", L"Scheduled for restart", L"再起動時に削除予定", L"다시 시작할 때 제거 예정", L"Agendado para a reinicialização"},
    {L"失败", L"失敗", L"Failed", L"失敗", L"실패", L"Falha"},
    {L"桌面报告", L"桌面報告", L"Desktop report", L"デスクトップのレポート", L"바탕 화면 보고서", L"Relatório na área de trabalho"},
    {L"用法：OinkCleanup.exe [--report | --remove-all | --keep-settings]", L"用法：OinkCleanup.exe [--report | --remove-all | --keep-settings]", L"Usage: OinkCleanup.exe [--report | --remove-all | --keep-settings]", L"使い方：OinkCleanup.exe [--report | --remove-all | --keep-settings]", L"사용법: OinkCleanup.exe [--report | --remove-all | --keep-settings]", L"Uso: OinkCleanup.exe [--report | --remove-all | --keep-settings]"},
    {L"报告已复制。", L"報告已複製。", L"Report copied.", L"レポートをコピーしました。", L"보고서를 복사했습니다.", L"Relatório copiado."},
    {L"Oink 进程", L"Oink 程序", L"Oink processes", L"Oink プロセス", L"Oink 프로세스", L"Processos do Oink"},
    {L"计划任务", L"排程工作", L"Scheduled tasks", L"スケジュールされたタスク", L"예약 작업", L"Tarefas agendadas"},
    {L"Oink 服务", L"Oink 服務", L"Oink service", L"Oink サービス", L"Oink 서비스", L"Serviço do Oink"},
    {L"Windows 集成", L"Windows 整合", L"Windows integrations", L"Windows との統合", L"Windows 통합", L"Integrações com o Windows"},
    {L"用户配置文件", L"使用者設定檔", L"User profiles", L"ユーザープロファイル", L"사용자 프로필", L"Perfis de usuário"},
    {L"虚拟麦克风", L"虛擬麥克風", L"Virtual microphone", L"仮想マイク", L"가상 마이크", L"Microfone virtual"},
    {L"Windows Installer 注册", L"Windows Installer 註冊", L"Windows Installer registration", L"Windows Installer の登録", L"Windows Installer 등록", L"Registro no Windows Installer"},
    {L"Oink 文件", L"Oink 檔案", L"Oink files", L"Oink ファイル", L"Oink 파일", L"Arquivos do Oink"},
    {L"以下文件仍被占用。关闭列出的程序后再次运行清理工具，或重启 Windows 后再次运行。", L"以下檔案仍在使用中。請關閉列出的程式後再次執行清理工具，或重新啟動 Windows 後再次執行。", L"These files are still in use. Close the listed programs and run the cleanup tool again, or restart Windows and run it again.", L"次のファイルは使用中です。表示されたプログラムを閉じてクリーンアップツールを再実行するか、Windows を再起動してから再実行してください。", L"다음 파일이 아직 사용 중입니다. 표시된 프로그램을 닫고 정리 도구를 다시 실행하거나, Windows를 다시 시작한 후 다시 실행하세요.", L"Estes arquivos ainda estão em uso. Feche os programas listados e execute a ferramenta de limpeza novamente, ou reinicie o Windows e execute-a de novo."},
    {L"占用的文件", L"使用中的檔案", L"File in use", L"使用中のファイル", L"사용 중인 파일", L"Arquivo em uso"},
    {L"Windows 未能识别占用该文件的程序。", L"Windows 無法識別正在使用該檔案的程式。", L"Windows could not identify the program using this file.", L"Windows はこのファイルを使用しているプログラムを特定できませんでした。", L"Windows에서 이 파일을 사용 중인 프로그램을 확인하지 못했습니다.", L"O Windows não conseguiu identificar o programa que está usando este arquivo."},
    {L"尚未清理 Oink。请查看报告中的 Windows Installer 状态。", L"尚未清理 Oink。請檢視報告中的 Windows Installer 狀態。", L"Oink cleanup did not start. See the report for the Windows Installer status.", L"Oink のクリーンアップは開始されていません。レポートで Windows Installer の状態を確認してください。", L"Oink 정리를 시작하지 않았습니다. 보고서에서 Windows Installer 상태를 확인하세요.", L"A limpeza do Oink não foi iniciada. Consulte no relatório o estado do Windows Installer."},
    {L"Windows Installer 正在处理另一项安装。请等它完成后再运行清理工具。如果一直没有结束，请重启 Windows 后再试。", L"Windows Installer 正在處理另一項安裝。請等它完成後再執行清理工具。如果一直沒有結束，請重新啟動 Windows 後重試。", L"Windows Installer is processing another installation. Run the cleanup tool again after it finishes. If it does not finish, restart Windows and try again.", L"Windows Installer は別のインストールを処理中です。完了後にクリーンアップツールを再実行してください。終わらない場合は、Windows を再起動してからもう一度お試しください。", L"Windows Installer가 다른 설치를 처리하고 있습니다. 완료 후 정리 도구를 다시 실행하세요. 완료되지 않으면 Windows를 다시 시작한 뒤 다시 시도하세요.", L"O Windows Installer está processando outra instalação. Execute a ferramenta de limpeza de novo quando ela terminar. Se ela não terminar, reinicie o Windows e tente novamente."},
    {L"无法确认 Windows Installer 已完成安装或回滚。请先完成原安装或按 Windows 提示撤销，再运行清理工具。", L"無法確認 Windows Installer 已完成安裝或復原。請先完成原安裝或依 Windows 提示復原，再執行清理工具。", L"Windows Installer may still have work pending. Finish the original installation or let Windows roll it back, then run cleanup again.", L"Windows Installer の完了を確認できません。元のインストールを完了するか、Windows の案内に従って元に戻してから、再度実行してください。", L"Windows Installer가 완료되었는지 확인할 수 없습니다. 원래 설치를 완료하거나 Windows 안내에 따라 취소한 뒤 정리 도구를 다시 실행하세요.", L"Não foi possível confirmar que o Windows Installer terminou. Conclua a instalação original ou deixe o Windows desfazê-la e execute a limpeza de novo."},
    {L"上次 Oink 安装还没有结束。请运行当时的安装包，按 Windows 提示完成或撤销安装，再运行清理工具。", L"上次 Oink 安裝尚未結束。請執行當時的安裝程式，依 Windows 提示完成或復原安裝，再執行清理工具。", L"An Oink installation is unfinished. Run the original installer and follow Windows prompts to finish or roll back, then run cleanup again.", L"Oink のインストールが未完了です。元のインストーラーで Windows の案内に従って完了するか元に戻してから、再度実行してください。", L"Oink 설치가 끝나지 않았습니다. 원래 설치 프로그램에서 Windows 안내에 따라 완료하거나 취소한 뒤 정리 도구를 다시 실행하세요.", L"Uma instalação do Oink não terminou. Execute o instalador original, siga as instruções do Windows para concluir ou desfazer a instalação e execute a limpeza de novo."},
    {L"其他软件的安装还没有结束。请先完成或撤销那次安装，再运行清理工具。", L"其他軟體的安裝尚未結束。請先完成或復原該次安裝，再執行清理工具。", L"Finish or roll back the pending installation of another app before running cleanup again.", L"他のアプリのインストールを完了するか元に戻してから、再度実行してください。", L"다른 앱의 설치를 완료하거나 취소한 뒤 정리 도구를 다시 실행하세요.", L"Conclua ou desfaça a instalação pendente de outro app antes de executar a limpeza de novo."},
};
static_assert(ARRAYSIZE(words) == static_cast<size_t>(Message::installerForeign) + 1);
constexpr UINT phaseMessage = WM_APP + 1, doneMessage = WM_APP + 2;
constexpr int startId = 101, closeId = 102, copyId = 103;

std::string utf8(const Text& text) {
    const auto size = static_cast<int>(text.size());
    const auto bytes = WideCharToMultiByte(CP_UTF8, 0, text.data(), size, nullptr, 0, nullptr, nullptr);
    std::string result(bytes, '\0');
    if (bytes) WideCharToMultiByte(CP_UTF8, 0, text.data(), size, result.data(), bytes, nullptr, nullptr);
    return result;
}

Text summary(const Report& report) {
    if (report.installerBlocked) return tr(Message::installerNotStarted);
    Text text = tr(report.dry ? Message::dry : (report.errors || report.installerOutcome != InstallerOutcome::ready) ? Message::incomplete : Message::completed);
    if (report.deferred) text += Text(L" ") + tr(Message::reboot);
    if (report.dry && !report.found && !report.errors && report.installerOutcome == InstallerOutcome::ready)
        text += Text(L" ") + tr(Message::empty);
    return text;
}

int exitCode(const Report& report) {
    return report.errors || report.installerOutcome != InstallerOutcome::ready
        ? 2 : report.deferred ? ERROR_SUCCESS_REBOOT_REQUIRED : 0;
}

Text details(const Report& report) {
    if (report.filesInUse.empty()) return report.body;
    Text text = Text(tr(Message::sharingAdvice)) + L"\r\n";
    for (const auto& item : report.filesInUse) text += item;
    return text + L"\r\n" + report.body;
}

void print(const Text& text) {
    if (!GetStdHandle(STD_OUTPUT_HANDLE) || GetStdHandle(STD_OUTPUT_HANDLE) == INVALID_HANDLE_VALUE)
        AttachConsole(ATTACH_PARENT_PROCESS);
    const auto output = GetStdHandle(STD_OUTPUT_HANDLE);
    if (!output || output == INVALID_HANDLE_VALUE) return;
    DWORD mode = 0, written = 0;
    if (GetConsoleMode(output, &mode)) WriteConsoleW(output, text.data(), static_cast<DWORD>(text.size()), &written, nullptr);
    else {
        const auto bytes = utf8(text);
        WriteFile(output, bytes.data(), static_cast<DWORD>(bytes.size()), &written, nullptr);
    }
}

bool clip(HWND window, const Text& text) {
    const auto size = (text.size() + 1) * sizeof(wchar_t);
    HGLOBAL memory = GlobalAlloc(GMEM_MOVEABLE, size);
    if (!memory) return false;
    void* buffer = GlobalLock(memory);
    if (!buffer) {
        GlobalFree(memory);
        return false;
    }
    memcpy(buffer, text.c_str(), size);
    GlobalUnlock(memory);
    bool ok = false;
    if (OpenClipboard(window)) {
        ok = EmptyClipboard() && SetClipboardData(CF_UNICODETEXT, memory) != nullptr;
        CloseClipboard();
    }
    if (!ok) GlobalFree(memory);
    return ok;
}

// Both rectangles are in screen pixels, including the non-client frame.
// Preserve the proposed position wherever the whole window fits.
constexpr RECT fitWindow(RECT proposed, RECT work) {
    const auto width = std::min(proposed.right - proposed.left, work.right - work.left);
    const auto height = std::min(proposed.bottom - proposed.top, work.bottom - work.top);
    const auto x = std::clamp(proposed.left, work.left, work.right - width);
    const auto y = std::clamp(proposed.top, work.top, work.bottom - height);
    return {x, y, x + width, y + height};
}

static_assert(fitWindow({30, 30, 1170, 825}, {0, 0, 1024, 708}).bottom == 708);
static_assert(fitWindow({0, 0, 1040, 740}, {0, 0, 1024, 688}).right == 1024);
static_assert(fitWindow({-700, 0, 60, 530}, {-1024, 48, 0, 768}).left == -760);
static_assert(fitWindow({-700, 0, 60, 530}, {-1024, 48, 0, 768}).top == 48);

RECT fitWindow(RECT proposed, HMONITOR monitor) {
    MONITORINFO info{};
    info.cbSize = sizeof(info);
    return GetMonitorInfoW(monitor, &info) ? fitWindow(proposed, info.rcWork) : proposed;
}

struct Window {
    HWND status = nullptr, edit = nullptr, choice = nullptr, progress = nullptr;
    HWND start = nullptr, close = nullptr, copy = nullptr;
    bool busy = true, final = false;
    int result = 0;
    Text report;
    std::thread worker;
    UINT dpi = USER_DEFAULT_SCREEN_DPI;
    HFONT font = nullptr;
    HMONITOR dpiMonitor = nullptr;

    ~Window() { if (font) DeleteObject(font); }
    int px(int value) const { return MulDiv(value, static_cast<int>(dpi), USER_DEFAULT_SCREEN_DPI); }

    void scale(UINT next) {
        dpi = next;
        NONCLIENTMETRICSW metrics{};
        metrics.cbSize = sizeof(metrics);
        if (!SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS, sizeof(metrics), &metrics, 0, dpi)) return;
        const auto replacement = CreateFontIndirectW(&metrics.lfMessageFont);
        if (!replacement) return;
        for (HWND control : {status, edit, choice, start, copy, close})
            SendMessageW(control, WM_SETFONT, reinterpret_cast<WPARAM>(replacement), TRUE);
        if (font) DeleteObject(font);
        font = replacement;
    }

    void layout(int width, int height) const {
        MoveWindow(status, px(16), px(15), width - px(32), px(40), TRUE);
        MoveWindow(edit, px(16), px(58), width - px(32), height - px(145), TRUE);
        // Use the edit's actual client area (excluding the themed border)
        // and its selected font so the bottom row is always a complete line.
        RECT area{};
        GetClientRect(edit, &area);
        const auto dc = GetDC(edit);
        if (dc && font) {
            const auto old = SelectObject(dc, font);
            TEXTMETRICW text{};
            if (GetTextMetricsW(dc, &text) && text.tmHeight > 0) {
                InflateRect(&area, -px(1), -px(1));
                area.bottom -= (area.bottom - area.top) % text.tmHeight;
                SendMessageW(edit, EM_SETRECT, 0, reinterpret_cast<LPARAM>(&area));
            }
            SelectObject(dc, old);
        }
        if (dc) ReleaseDC(edit, dc);
        MoveWindow(choice, px(16), height - px(78), width - px(32), px(120), TRUE);
        MoveWindow(progress, px(16), height - px(78), width - px(32), px(18), TRUE);
        for (HWND button : {start, copy})
            MoveWindow(button, width - px(294), height - px(41), px(132), px(27), TRUE);
        MoveWindow(close, width - px(150), height - px(41), px(134), px(27), TRUE);
    }

    void run(HWND window, bool scan, bool keep) {
        if (worker.joinable()) worker.join();
        busy = true;
        SetWindowTextW(status, tr(Message::working));
        EnableWindow(start, FALSE);
        EnableWindow(close, FALSE);
        EnableWindow(choice, FALSE);
        ShowWindow(progress, SW_SHOW);
        SendMessageW(progress, PBM_SETMARQUEE, TRUE, 0);
        worker = std::thread([window, scan, keep] {
            auto result = std::make_unique<Report>(cleanup(scan, keep, [window](const wchar_t* phase) {
                PostMessageW(window, phaseMessage, 0, reinterpret_cast<LPARAM>(phase));
            }));
            if (!scan) saveReport(*result);
            if (PostMessageW(window, doneMessage, scan, reinterpret_cast<LPARAM>(result.get()))) result.release();
        });
    }
};

HWND child(HWND parent, const wchar_t* control, const wchar_t* title, DWORD style, int id = 0) {
    const auto window = CreateWindowExW(equal(control, L"EDIT") ? WS_EX_CLIENTEDGE : 0,
        control, title, WS_CHILD | WS_VISIBLE | style, 0, 0, 0, 0, parent,
        reinterpret_cast<HMENU>(static_cast<INT_PTR>(id)), GetModuleHandleW(nullptr), nullptr);
    return window;
}

LRESULT CALLBACK windowProc(HWND hwnd, UINT event, WPARAM wparam, LPARAM lparam) {
    auto* ui = reinterpret_cast<Window*>(GetWindowLongPtrW(hwnd, GWLP_USERDATA));
    if (event == WM_NCCREATE) {
        ui = static_cast<Window*>(reinterpret_cast<CREATESTRUCTW*>(lparam)->lpCreateParams);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(ui));
    }
    if (!ui) return DefWindowProcW(hwnd, event, wparam, lparam);
    switch (event) {
    case WM_CREATE:
        ui->status = child(hwnd, L"STATIC", L"", SS_LEFT);
        ui->edit = child(hwnd, L"EDIT", L"", ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | WS_VSCROLL | WS_TABSTOP);
        ui->choice = child(hwnd, L"COMBOBOX", L"", CBS_DROPDOWNLIST | WS_TABSTOP);
        SendMessageW(ui->choice, CB_ADDSTRING, 0, reinterpret_cast<LPARAM>(tr(Message::removeAll)));
        SendMessageW(ui->choice, CB_ADDSTRING, 0, reinterpret_cast<LPARAM>(tr(Message::keep)));
        SendMessageW(ui->choice, CB_SETCURSEL, 0, 0);
        ui->progress = child(hwnd, PROGRESS_CLASSW, L"", PBS_MARQUEE);
        ui->start = child(hwnd, L"BUTTON", tr(Message::remove), WS_TABSTOP | BS_DEFPUSHBUTTON, startId);
        ui->copy = child(hwnd, L"BUTTON", tr(Message::copy), WS_TABSTOP, copyId);
        ShowWindow(ui->copy, SW_HIDE);
        ui->close = child(hwnd, L"BUTTON", tr(Message::cancel), WS_TABSTOP, closeId);
        ui->scale(GetDpiForWindow(hwnd));
        ui->run(hwnd, true, false);
        return 0;
    case WM_DPICHANGED: {
        ui->scale(HIWORD(wparam));
        const auto proposed = reinterpret_cast<const RECT*>(lparam);
        // SetWindowPos can query minimum size while still on the old monitor.
        ui->dpiMonitor = MonitorFromRect(proposed, MONITOR_DEFAULTTONEAREST);
        const auto rect = fitWindow(*proposed, ui->dpiMonitor);
        SetWindowPos(hwnd, nullptr, rect.left, rect.top, rect.right - rect.left,
            rect.bottom - rect.top, SWP_NOACTIVATE | SWP_NOZORDER);
        ui->dpiMonitor = nullptr;
        // Clamping can leave the pixel size unchanged, with no WM_SIZE.
        RECT client{};
        if (GetClientRect(hwnd, &client)) ui->layout(client.right, client.bottom);
        return 0;
    }
    case WM_SIZE:
        if (wparam != SIZE_MINIMIZED && ui->edit) ui->layout(LOWORD(lparam), HIWORD(lparam));
        return 0;
    case WM_GETMINMAXINFO: {
        auto* range = reinterpret_cast<MINMAXINFO*>(lparam);
        const auto monitor = ui->dpiMonitor ? ui->dpiMonitor : MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        const auto minimum = fitWindow({0, 0, ui->px(520), ui->px(370)}, monitor);
        range->ptMinTrackSize = {minimum.right - minimum.left, minimum.bottom - minimum.top};
        return 0;
    }
    case phaseMessage:
        SetWindowTextW(ui->status, reinterpret_cast<const wchar_t*>(lparam));
        return 0;
    case doneMessage: {
        const std::unique_ptr<Report> done(reinterpret_cast<Report*>(lparam));
        ui->busy = false;
        ui->final = !wparam || done->installerOutcome != InstallerOutcome::ready;
        ShowWindow(ui->progress, SW_HIDE);
        SendMessageW(ui->progress, PBM_SETMARQUEE, FALSE, 0);
        EnableWindow(ui->close, TRUE);
        if (!ui->final) {
            const auto title = !done->found && !done->errors && done->installerOutcome == InstallerOutcome::ready
                ? Message::empty : Message::confirm;
            SetWindowTextW(ui->status, tr(title));
            SetWindowTextW(ui->edit, done->body.c_str());
            EnableWindow(ui->choice, TRUE);
            EnableWindow(ui->start, title != Message::empty);
        } else {
            ShowWindow(ui->choice, SW_HIDE);
            ui->result = exitCode(*done);
            const auto heading = summary(*done);
            const auto content = details(*done);
            ui->report = heading + L"\r\n\r\n" + content;
            SetWindowTextW(ui->status, heading.c_str());
            SetWindowTextW(ui->edit, content.c_str());
            SetWindowTextW(ui->close, tr(Message::close));
            ShowWindow(ui->start, SW_HIDE);
            ShowWindow(ui->copy, SW_SHOW);
        }
        return 0;
    }
    case WM_COMMAND:
        if (!ui->busy && LOWORD(wparam) == startId && !ui->final && IsWindowEnabled(ui->start)) {
            const bool keep = SendMessageW(ui->choice, CB_GETCURSEL, 0, 0) == 1;
            ShowWindow(ui->choice, SW_HIDE);
            ui->run(hwnd, false, keep);
        } else if (!ui->busy && LOWORD(wparam) == copyId) {
            if (clip(hwnd, ui->report)) SetWindowTextW(ui->status, tr(Message::copied));
            else MessageBoxW(hwnd, tr(Message::error), tr(Message::copy), MB_ICONERROR);
        } else if (!ui->busy && (LOWORD(wparam) == closeId || LOWORD(wparam) == IDCANCEL)) DestroyWindow(hwnd);
        return 0;
    case WM_CLOSE:
        if (!ui->busy) DestroyWindow(hwnd);
        return 0;
    case WM_DESTROY:
        PostQuitMessage(ui->result);
        return 0;
    default:
        return DefWindowProcW(hwnd, event, wparam, lparam);
    }
}
}

const wchar_t* tr(Message message) {
    const auto& row = words[static_cast<size_t>(message)];
    const LANGID language = GetUserDefaultUILanguage();
    switch (PRIMARYLANGID(language)) {
    case LANG_CHINESE: {
        // Same split as the installer's messages (InstallerCA.cpp): Taiwan,
        // Hong Kong and Macau read Traditional Chinese.
        const auto region = SUBLANGID(language);
        return region == SUBLANG_CHINESE_TRADITIONAL || region == SUBLANG_CHINESE_HONGKONG ||
            region == SUBLANG_CHINESE_MACAU ? row.zh_hant : row.zh;
    }
    case LANG_JAPANESE: return row.ja;
    case LANG_KOREAN: return row.ko;
    case LANG_PORTUGUESE: return row.pt_br;
    default: return row.en;
    }
}

Text folder(REFKNOWNFOLDERID id) {
    PWSTR value = nullptr;
    if (FAILED(SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, nullptr, &value))) return {};
    Text result(value);
    CoTaskMemFree(value);
    return result;
}

Text newId() {
    GUID id{};
    wchar_t text[39];
    if (FAILED(CoCreateGuid(&id)) || !StringFromGUID2(id, text, ARRAYSIZE(text))) return {};
    return Text(text + 1, 36);
}

void Report::line(Message state, const Text& item) {
    found += state == Message::found;
    deferred += state == Message::deferred;
    body += Text(tr(state)) + L"  " + item + L"\r\n";
}

void Report::failure(const Text& object, const Text& action, DWORD code, bool itemFailure) {
    if (itemFailure) ++errors;
    wchar_t* message = nullptr;
    const auto length = FormatMessageW(FORMAT_MESSAGE_ALLOCATE_BUFFER | FORMAT_MESSAGE_FROM_SYSTEM |
        FORMAT_MESSAGE_IGNORE_INSERTS, nullptr, code, 0, reinterpret_cast<wchar_t*>(&message), 0, nullptr);
    Text detail = length ? Text(message, length) : L"";
    if (message) LocalFree(message);
    while (!detail.empty() && (detail.back() == L'\r' || detail.back() == L'\n')) detail.pop_back();
    wchar_t number[32];
    swprintf_s(number, L"0x%08lX", code);
    line(Message::error, object + L" | " + action + L" | " + number + L" " + detail);
}

void Report::phase(Message message) {
    if (progress) progress(tr(message));
}

Text saveReport(Report& report) {
    const auto desktop = folder(FOLDERID_Desktop);
    const auto path = join(desktop, L"OinkCleanup-" + newId() + L".txt");
    if (desktop.empty()) {
        report.failure(tr(Message::log), L"SHGetKnownFolderPath", ERROR_PATH_NOT_FOUND);
        return {};
    }
    File file(CreateFileW(path.c_str(), GENERIC_WRITE, FILE_SHARE_READ, nullptr, CREATE_NEW,
        FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT, nullptr));
    if (!file) {
        report.failure(path, L"CreateFile(report)", GetLastError());
        return {};
    }
    report.body += Text(tr(Message::log)) + L"  " + path + L"\r\n";
    const auto bytes = "\xEF\xBB\xBF" + utf8(summary(report) + L"\r\n\r\n" + details(report));
    DWORD written = 0;
    if (!WriteFile(file, bytes.data(), static_cast<DWORD>(bytes.size()), &written, nullptr) || written != bytes.size())
        report.failure(path, L"WriteFile(report)", written ? ERROR_WRITE_FAULT : GetLastError());
    return path;
}

int WINAPI wWinMain(HINSTANCE instance, HINSTANCE, PWSTR, int show) {
    // The elevated download must resolve Windows dependencies from Windows,
    // even when the executable sits beside unrelated files. The linker
    // applies the same restriction to imports loaded before this entry.
    if (!SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)) return 2;
    int count = 0;
    auto** args = CommandLineToArgvW(GetCommandLineW(), &count);
    const Text option = args && count == 2 ? args[1] : L"";
    LocalFree(args);
    if (option == L"--report" || option == L"--remove-all" || option == L"--keep-settings") {
        auto report = cleanup(option == L"--report", option == L"--keep-settings");
        saveReport(report);
        print(summary(report) + L"\r\n\r\n" + details(report));
        return exitCode(report);
    }
    if (count != 1) {
        print(Text(tr(Message::usage)) + L"\r\n");
        return 64;
    }
    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    const INITCOMMONCONTROLSEX controls{sizeof(controls), ICC_PROGRESS_CLASS};
    InitCommonControlsEx(&controls);
    WNDCLASSW cls{};
    cls.lpfnWndProc = windowProc;
    cls.hInstance = instance;
    cls.hCursor = LoadCursorW(nullptr, IDC_ARROW);
    cls.hIcon = LoadIconW(nullptr, IDI_APPLICATION);
    cls.hbrBackground = GetSysColorBrush(COLOR_BTNFACE);
    cls.lpszClassName = L"OinkCleanupWindow";
    RegisterClassW(&cls);
    Window ui;
    ui.dpi = GetDpiForSystem();
    const auto window = CreateWindowExW(0, cls.lpszClassName, tr(Message::title),
        WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, CW_USEDEFAULT, CW_USEDEFAULT, ui.px(760), ui.px(530),
        nullptr, nullptr, instance, &ui);
    if (!window) return 2;
    RECT initial{};
    if (GetWindowRect(window, &initial)) {
        initial.right = initial.left + ui.px(760);
        initial.bottom = initial.top + ui.px(530);
        const auto rect = fitWindow(initial, MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST));
        SetWindowPos(window, nullptr, rect.left, rect.top, rect.right - rect.left,
            rect.bottom - rect.top, SWP_NOACTIVATE | SWP_NOZORDER);
    }
    ShowWindow(window, show);
    MSG event{};
    BOOL received;
    while ((received = GetMessageW(&event, nullptr, 0, 0)) > 0) {
        if (!IsDialogMessageW(window, &event)) {
            TranslateMessage(&event);
            DispatchMessageW(&event);
        }
    }
    if (ui.worker.joinable()) ui.worker.join();
    return received < 0 ? 2 : static_cast<int>(event.wParam);
}
