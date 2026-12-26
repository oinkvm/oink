import { useEffect, useState } from 'react';
import { Button, Dialog, toast } from 'oink-ui';
import type { DialogProps } from 'oink-ui';
import { transport } from '../api/transport';
import { tr } from '../i18n';

export function IdentityNotice({container, onPair}: {container: HTMLElement; onPair: () => void}) {
  const [open, setOpen] = useState(false);
  useEffect(() => {
    let active = true;
    void transport.shell<boolean>('identity_rebuilt_notice', {dismiss:false})
      .then(pending => { if (active) setOpen(pending); })
      .catch(() => { if (active) toast.danger({title:tr('操作失败')}); });
    return () => { active = false; };
  }, []);
  const close = (pair: boolean) => {
    setOpen(false);
    void transport.shell('identity_rebuilt_notice', {dismiss:true})
      .catch(() => toast.danger({title:tr('操作失败')}));
    if (pair) onPair();
  };
  return <Dialog {...({contained:true} as Partial<DialogProps>)} open={open}
    onOpenChange={value => { if (!value) close(false); }} container={container} size={420}
    title={tr('本机身份已重新生成')}
    description={tr('本机身份文件已损坏，Oink 已生成新身份。你需要和其他设备重新配对，设置已保留。')}
    actions={<><Button onClick={() => close(false)}>{tr('知道了')}</Button>
      <Button variant="accent" onClick={() => close(true)}>{tr('去配对')}</Button></>}/>;
}
