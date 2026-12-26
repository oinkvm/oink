// @vitest-environment jsdom
import {cleanup,fireEvent,render,screen,waitFor} from '@testing-library/react';
import {it,expect,vi,afterEach} from 'vitest';
import {setLanguage} from '../i18n';
import {transport} from '../api/transport';
import {IdentityNotice} from './IdentityNotice';
afterEach(()=>{cleanup();vi.restoreAllMocks();vi.unstubAllGlobals();});
it.each([true,false])('acknowledges the one-time identity notice (pair=%s)',async pair=>{
  setLanguage('zh-Hans');
  vi.stubGlobal("matchMedia",()=>({matches:true,addEventListener(){},removeEventListener(){}}));
  vi.stubGlobal("ResizeObserver",class{observe(){}unobserve(){}disconnect(){}});
  let pending=true;
  vi.spyOn(transport,'shell').mockImplementation(async (_cmd,args)=>{
    const show=pending;
    if(args?.dismiss)pending=false;
    return show as never;
  });
  const open=vi.fn();
  const show=()=>render(<IdentityNotice container={document.body} onPair={open}/>);
  const view=show();
  expect(await screen.findByText(/需要.*重新配对/)).toBeTruthy();
  fireEvent.click(screen.getByRole('button',{name:pair?'去配对':'知道了'}));
  await waitFor(()=>expect(pending).toBe(false));
  expect(open).toHaveBeenCalledTimes(pair?1:0);
  view.unmount();show();
  await waitFor(()=>expect(transport.shell).toHaveBeenCalledTimes(3));
  expect(screen.queryByText(/需要.*重新配对/)).toBeNull();
});
