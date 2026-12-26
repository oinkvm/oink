// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { setLanguage } from '../i18n';
import { transport } from '../api/transport';
import { StartupPanel } from './StartupPanel';

afterEach(() => { cleanup(); vi.restoreAllMocks(); });
const cases = [
  ['waiting: CreateFileW os error 231','正在等待 Oink 服务启动…','Waiting for the Oink service to start…',false,false],
  ['startup_missing: 1060','Oink 服务没有安装',"The Oink service isn't installed",false,true],
  ['startup_stopped: 1067','Oink 服务已停止','The Oink service is stopped',false,true],
  ['startup_disabled: 1058','Oink 服务已被禁用','The Oink service is disabled',true,false],
  ['startup_session: WTSDisconnected','请在这台电脑前登录后使用','Sign in at this PC to use Oink',true,false],
  ['oink_update_in_progress','上次更新没有完成',"The last update didn't finish",false,true],
  ['oink_installation_registration','Windows 安装登记不完整','Windows installation registration is incomplete',false,true],
  ['oink_msi_recovery_running','正在完成上次的安装或卸载…','Finishing the previous installation or uninstall…',false,false],
  ['oink_msi_recovery_removed','Oink 已卸载','Oink has been uninstalled',false,false],
  ['oink_uninstall_interrupted','上次卸载没有完成',"The last uninstall didn't finish",false,true],
  ['rdp','远程桌面期间共享已暂停','Sharing is paused during Remote Desktop',false,false],
  ['backend_exited:123','Oink 后台启动后意外退出',"Oink's background process quit unexpectedly",false,true],
  ['input service identity verification failed','Oink 服务身份验证失败','Oink service identity verification failed',false,true],
] as const;
for (const zh of [true,false]) {
  it.each(cases)('renders %s and discloses its raw diagnostic on demand (' + (zh?'zh':'en') + ')', async (raw, cn, en, retry, download) => {
    setLanguage(zh ? 'zh-Hans' : 'en');
    vi.spyOn(transport,'shell').mockResolvedValue('SCM sample');
    const {container}=render(<StartupPanel raw={raw}/>);
    expect(screen.getByRole('heading',{name:zh?cn:en})).toBeTruthy();
    expect(container.querySelector('.ok-empty__desc')?.textContent).not.toMatch(/[。.]$/);
    expect(Boolean(screen.queryByText(zh?'重试':'Retry'))).toBe(retry);
    expect(Boolean(screen.queryByText(zh?'下载安装包':'Download installer'))).toBe(download);
    expect(container.querySelector('pre')).toBeNull();
    fireEvent.click(screen.getByText(zh?'技术详情':'Technical details'));
    expect((await screen.findByText(/SCM sample/)).textContent).toContain(raw);
  });
}

// Every diagnosis and every action is translated; nothing falls back to English.
const localized = {
  'zh-Hant': ['Oink 服務已被停用', '請開啟「服務」，將 OinkInput 的啟動類型改為「自動」並啟動它。服務就緒後，Oink 會自動連線', '重試', '開啟「服務」', '複製診斷資訊', '開啟記錄資料夾', '技術詳細資料', '下載安裝檔'],
  ja: ['Oink サービスが無効になっています', '「サービス」を開き、OinkInput のスタートアップの種類を「自動」に変更して開始してください。サービスの準備ができると、Oink は自動的に接続します', '再試行', '「サービス」を開く', '診断情報をコピー', 'ログフォルダを開く', '技術的な詳細', 'インストーラーをダウンロード'],
  ko: ['Oink 서비스가 사용 안 함으로 설정되어 있습니다', '‘서비스’에서 OinkInput의 시작 유형을 ‘자동’으로 변경한 후 시작하세요. 서비스가 준비되면 Oink가 자동으로 연결됩니다', '다시 시도', '‘서비스’ 열기', '진단 정보 복사', '로그 폴더 열기', '기술 세부 정보', '설치 프로그램 다운로드'],
  'pt-BR': ['O serviço do Oink está desativado', 'Abra “Serviços”, mude o tipo de inicialização de OinkInput para “Automático” e inicie-o. O Oink conectará automaticamente quando o serviço estiver pronto', 'Tentar novamente', 'Abrir “Serviços”', 'Copiar informações de diagnóstico', 'Abrir pasta de logs', 'Detalhes técnicos', 'Baixar instalador'],
} as const;
it.each(['zh-Hant', 'ja', 'ko', 'pt-BR'] as const)('shows the diagnoses and their actions in %s', language => {
  setLanguage(language);
  const [title, description, retry, services, copyInfo, logs, details, download] = localized[language];
  const {container, rerender} = render(<StartupPanel raw="startup_disabled: 1058"/>);
  expect(screen.getByRole('heading', {name: title})).toBeTruthy();
  expect(container.querySelector('.ok-empty__desc')?.textContent).toBe(description);
  expect(screen.getAllByRole('button').map(button => button.textContent)).toEqual([retry, services, copyInfo, logs, details]);
  rerender(<StartupPanel raw="startup_missing: 1060"/>);
  expect(screen.getAllByRole('button').map(button => button.textContent)).toEqual([download, copyInfo, logs, details]);
  const seen = new Set<string>();
  for (const [raw, cn, en] of cases) {
    cleanup();
    const view = render(<StartupPanel raw={raw}/>);
    const heading = screen.getByRole('heading').textContent!;
    const text = view.container.querySelector('.ok-empty__desc')!.textContent!;
    for (const shown of [heading, text]) {
      expect(shown).not.toBe('');
      expect(shown).not.toMatch(/[。.]$/);
    }
    expect([cn, en]).not.toContain(heading);
    seen.add(heading);
  }
  expect(seen.size).toBe(cases.length);
});

it.each([
  ['zh-Hans', '更新已安装，请重启 Windows 完成更新'],
  ['zh-Hant', '更新已安裝，請重新啟動 Windows 以完成更新'],
  ['en', 'The update is installed. Restart Windows to finish the update'],
  ['ja', '更新プログラムがインストールされました。Windows を再起動して更新を完了してください'],
  ['ko', '업데이트가 설치되었습니다. Windows를 다시 시작하여 업데이트를 완료하세요'],
  ['pt-BR', 'A atualização foi instalada. Reinicie o Windows para concluir'],
] as const)('only the typed reboot stage displays the reboot panel in %s', (language, title) => {
  setLanguage(language);
  const {rerender} = render(<StartupPanel raw="oink_update_in_progress awaiting_reboot"/>);
  expect(screen.queryByRole('heading', {name: title})).toBeNull();
  rerender(<StartupPanel raw={{updateStage: 'awaiting_reboot'}}/>);
  expect(screen.getByRole('heading', {name: title})).toBeTruthy();
  expect(screen.getAllByRole('button')).toHaveLength(3);
});

it('keeps recovery actions on the shell while the backend is unavailable', async () => {
  setLanguage('en');
  const call = vi.spyOn(transport, 'shell').mockResolvedValue('SCM state=1');
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, 'clipboard', {configurable: true, value: {writeText}});
  const { rerender } = render(<StartupPanel raw="startup_disabled: os error 2"/>);
  fireEvent.click(screen.getByText('Retry'));
  fireEvent.click(screen.getByText('Open Services'));
  fireEvent.click(screen.getByText('Open log folder'));
  fireEvent.click(screen.getByText('Copy diagnostic info'));
  expect(call).toHaveBeenCalledWith('startup_retry');
  expect(call).toHaveBeenCalledWith('startup_open_services');
  expect(call).toHaveBeenCalledWith('startup_open_logs');
  await vi.waitFor(() => expect(writeText).toHaveBeenCalledWith(expect.stringContaining('os error 2')));
  rerender(<StartupPanel raw="oink_update_in_progress"/>);
  fireEvent.click(screen.getByText('Download installer'));
  expect(call).toHaveBeenCalledWith('shell_open_url', {url:'https://github.com/oinkvm/oink/releases/latest'});
  rerender(<StartupPanel raw="oink_installation_registration"/>);
  fireEvent.click(screen.getByText('Download installer'));
  expect(call).toHaveBeenLastCalledWith('shell_open_url', {url:'https://github.com/oinkvm/oink/releases/latest'});
});

it.each([
  ['startup_damaged: SCM error 2','Oink 服务登记已损坏'],
  ['startup_unavailable: SCM','无法检查 Oink 服务'],
  ['oink_update_storage_unsafe','无法读取 Oink 更新记录'],
  ['startup_pipe: 2','Oink 服务无法建立连接'],
  ['startup_ipc: hello','Oink 后台无法响应'],
  ['unexpected','无法连接 Oink 后台'],
])('provides an actionable repair path for %s', (raw, title) => {
  setLanguage('zh-Hans');
  const open = vi.spyOn(transport, 'shell').mockResolvedValue(undefined);
  render(<StartupPanel raw={raw}/>);
  expect(screen.getByRole('heading').textContent).toBe(title);
  expect(screen.getByText(/配对和设置/)).toBeTruthy();
  expect(screen.queryByText(/清理工具|OinkCleanup/)).toBeNull();
  expect(screen.queryByText('重试')).toBeNull();
  fireEvent.click(screen.getByRole('button',{name:'下载安装包'}));
  expect(open).toHaveBeenCalledWith('shell_open_url', expect.objectContaining({url:'https://github.com/oinkvm/oink/releases/latest'}));
});

it('recognizes the service identity code without matching arbitrary diagnostic text',()=>{
  setLanguage('en');
  const {rerender}=render(<StartupPanel raw="startup_identity: 5"/>);
  expect(screen.getByRole('heading').textContent).toBe('Oink service identity verification failed');
  rerender(<StartupPanel raw="other error: identity verification failed"/>);
  expect(screen.getByRole('heading').textContent).not.toBe('Oink service identity verification failed');
});

it('does not tell users to reinstall or clear data on a failed identity recovery',()=>{
  setLanguage('zh-Hans');
  const view=render(<StartupPanel raw="startup_identity_file: 4"/>);
  expect(view.container.textContent).not.toMatch(/重装|清理工具|OinkCleanup|下载安装包/);
});
