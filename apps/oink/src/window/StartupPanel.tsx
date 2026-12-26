import { useEffect, useState } from 'react';
import { Button, EmptyState, Icon, OinkProvider, Spinner, Toaster, toast } from 'oink-ui';
import { startupKind, startupMessages } from '../i18n/problems';
import { useLanguage, tr } from '../i18n';
import { shell } from '../api/client';
import type { StartupStatus } from '../api/store';
import { transport } from '../api/transport';
import { PauseGlyph } from '../devices/icons';
import { version } from '../version';
import { DesktopWindow } from './DesktopWindow';
import { ResizeEdges } from './ResizeEdges';
import { revealWhenReady } from './ready';

export function StartupPanel({ raw }: { raw: StartupStatus }) {
  const kind = typeof raw === 'string' ? startupKind(raw) : raw.updateStage;
  useLanguage();
  const copy = kind === 'awaiting_reboot' ? null : startupMessages[kind];
  const [details, setDetails] = useState<string | null>(null);
  const diagnostic = async () => {
    const latest = await transport.shell<string>('startup_details');
    return [`Oink ${version}`, kind, typeof raw === 'string' ? raw : JSON.stringify(raw), latest].join('\n');
  };
  const run = (action: () => Promise<unknown>) => void action().catch(() => toast.danger({title: tr('操作失败')}));
  const retry = kind === 'disabled' || kind === 'session';
  const download = !retry && !['waiting','recovery','removed','rdp','identity_file','awaiting_reboot'].includes(kind);
  return <div className="boot-wrap"><div className="boot-content">
    <EmptyState className="boot" data-tone={kind} icon={kind === 'waiting' || kind === 'recovery' ? <Spinner/> : kind === 'rdp' ? <PauseGlyph/> : <Icon name={kind === 'removed' ? 'check' : kind === 'session' ? 'user' : kind === 'update' || kind === 'awaiting_reboot' ? 'refresh' : 'alert'}/>}
      title={tr(copy ? copy[0] : '更新已安装，请重启 Windows 完成更新')} description={copy ? tr(copy[1]) : undefined} actions={copy && <>
        {download && <Button variant="accent" onClick={() => run(() => shell.openUrl('https://github.com/oinkvm/oink/releases/latest'))}><Icon name="download"/>{tr('下载安装包')}</Button>}
        {retry && <Button variant="accent" onClick={() => run(() => transport.shell('startup_retry'))}>{tr('重试')}</Button>}
        {kind === 'disabled' && <Button onClick={() => run(() => transport.shell('startup_open_services'))}>{tr('打开「服务」')}</Button>}
      </>}/>
    <div className="boot__tools">
      <Button size="sm" variant="ghost" onClick={() => run(async () => { await navigator.clipboard.writeText(await diagnostic()); toast.success({title:tr('诊断信息已复制')}); })}><Icon name="copy"/>{tr('复制诊断信息')}</Button>
      <Button size="sm" variant="ghost" onClick={() => run(() => transport.shell('startup_open_logs'))}><Icon name="folder"/>{tr('打开日志文件夹')}</Button>
      <Button size="sm" variant="ghost" aria-expanded={details !== null} onClick={() => run(async () => setDetails(details === null ? await diagnostic() : null))}>{tr('技术详情')}<Icon name={details === null ? 'chevron-down' : 'chevron-up'}/></Button>
    </div>{details !== null && <pre className="boot__details">{details}</pre>}
  </div></div>;
}

export function StartupWindow({status}: {status: StartupStatus}) {
  const language = useLanguage();
  const [container, setContainer] = useState<HTMLDivElement | null>(null);
  useEffect(() => revealWhenReady(() => void shell.ready()), []);
  return <OinkProvider locale={language === 'zh-Hans' ? 'zh-CN' : 'en-US'}><div className="oink-app" data-view="main" data-platform="win">
    <div className="win-shadow" aria-hidden="true"><div className="win-shadow__shape"/></div>
    <DesktopWindow ref={setContainer} platform="win" state={{maximized:false,minimized:false,closed:false}} active title={tr('显示器排列')}
      onMinimize={() => void shell.mainCaption('minimize')} onToggleMaximize={() => void shell.mainCaption('toggle_maximize')} onClose={() => void shell.close()}
      onActivate={() => {}} navOpen={false} nav={() => null} onToggleNav={() => {}} onSideAction={action => { if (action === 'quit') void shell.quit(); }} version={version}>
      <div className="disp"><div className="disp__canvas"><StartupPanel key={typeof status === 'string' ? status : status.updateStage} raw={status}/></div></div>
    </DesktopWindow><ResizeEdges platform="win"/>{container && <Toaster container={container}/>}
  </div></OinkProvider>;
}
