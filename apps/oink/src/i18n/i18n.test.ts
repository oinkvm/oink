// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from 'vitest';
import { CATALOGS, LANGUAGES, formatFixed, formatList, formatNumber, languageName, resolveLanguage, secondaryName, setLanguage, tr } from '.';
import type { Message, MessageKey } from '.';
import { sourceText } from './catalog';
import { en } from './messages/en';

afterEach(() => { delete window.__OINK_SYSTEM_LANGUAGES__; vi.restoreAllMocks(); setLanguage('en'); });

describe('automatic language', () => {
  it.each(['zh', 'zh-Hans', 'zh-Hans-CN', 'zh-CN', 'zh-SG', 'ZH_cn'])('maps %s to Simplified Chinese', system => {
    expect(resolveLanguage('auto', system)).toBe('zh-Hans');
  });
  it.each(['ja', 'ja-JP', 'JA_jp', 'ja-Jpan-JP'])('maps %s to Japanese', system => {
    expect(resolveLanguage('auto', system)).toBe('ja');
  });
  it.each(['ko', 'ko-KR', 'ko_KP', 'ko-Kore-KR'])('maps %s to Korean', system => {
    expect(resolveLanguage('auto', system)).toBe('ko');
  });
  it.each(['pt', 'pt-BR', 'PT_br', 'pt-PT', 'pt-Latn-BR'])('maps %s to Brazilian Portuguese', system => {
    expect(resolveLanguage('auto', system)).toBe('pt-BR');
  });
  it.each(['zh-Hant', 'zh-Hant-CN', 'zh-Hant-TW', 'zh-TW', 'zh-HK', 'zh-MO', 'zh-Hant-HK', 'ZH_tw', 'zh_HANT_mo'])('maps %s to Traditional Chinese', system => {
    expect(resolveLanguage('auto', system)).toBe('zh-Hant');
  });
  it.each(['en-US', 'fr', '', 'zhx', 'zh-XX', 'zh-', 'yue-Hant-HK', 'jav', 'kok', 'ptx'])('maps %s to English', system => {
    expect(resolveLanguage('auto', system)).toBe('en');
  });
  it('honors preferred-language order and explicit choices', () => {
    expect(resolveLanguage('auto', ['en-US', 'zh-CN'])).toBe('en');
    expect(resolveLanguage('auto', ['zh-CN', 'en-US'])).toBe('zh-Hans');
    expect(resolveLanguage('auto', ['ja-JP', 'en-US'])).toBe('ja');
    expect(resolveLanguage('auto', ['zh-Hant', 'zh-CN'])).toBe('zh-Hant');
    expect(resolveLanguage('auto', ['zh-CN', 'zh-TW'])).toBe('zh-Hans');
    expect(resolveLanguage('auto', 'zh-Hans-TW')).toBe('zh-Hans');
    expect(resolveLanguage('zh-Hant', ['zh-CN'])).toBe('zh-Hant');
    expect(resolveLanguage('zh-TW', ['zh-TW'])).toBe('en');
    expect(resolveLanguage('auto', [])).toBe('en');
    expect(resolveLanguage('en', ['zh-CN'])).toBe('en');
    expect(resolveLanguage('zh-Hans', ['en-US'])).toBe('zh-Hans');
    expect(resolveLanguage('ja', ['en-US'])).toBe('ja');
    expect(resolveLanguage('ko', ['ja-JP'])).toBe('ko');
    expect(resolveLanguage('auto', ['pt-BR', 'en-US'])).toBe('pt-BR');
    expect(resolveLanguage('pt-BR', ['en-US'])).toBe('pt-BR');
  });
  it('uses the native macOS/Windows list even when the webview reports English', () => {
    vi.spyOn(navigator, 'language', 'get').mockReturnValue('en-US');
    vi.spyOn(navigator, 'languages', 'get').mockReturnValue(['en-US']);
    window.__OINK_SYSTEM_LANGUAGES__ = ['ko-KR', 'en-US'];
    setLanguage('auto');
    expect(document.documentElement.lang).toBe('ko');
    expect(tr('通用')).toBe('일반');
  });
  it('selects Traditional Chinese from the native list and switches the document language', () => {
    window.__OINK_SYSTEM_LANGUAGES__ = ['zh-TW', 'en-US'];
    setLanguage('auto');
    expect(document.documentElement.lang).toBe('zh-Hant');
    expect(tr('通用')).toBe('一般');
    window.__OINK_SYSTEM_LANGUAGES__ = ['zh-Hant-HK', 'zh-Hans-CN'];
    setLanguage('auto');
    expect(tr('设置')).toBe('設定');
    setLanguage('zh-Hans');
    expect(tr('设置')).toBe('设置');
  });
  it('selects Portuguese from the native list and switches the document language', () => {
    window.__OINK_SYSTEM_LANGUAGES__ = ['pt-BR', 'en-US'];
    setLanguage('auto');
    expect(document.documentElement.lang).toBe('pt-BR');
    expect(tr('设置')).toBe('Configurações');
  });
  it('uses browser preferences when running without a native shell', () => {
    vi.spyOn(navigator, 'language', 'get').mockReturnValue('en-US');
    vi.spyOn(navigator, 'languages', 'get').mockReturnValue(['ja-JP', 'en-US']);
    setLanguage('auto');
    expect(document.documentElement.lang).toBe('ja');
  });
});

const placeholders = (text: string) => [...new Set(text.match(/\{\d+\}/g) ?? [])].sort();
const forms = (message: Message) => typeof message === 'string' ? [message] : Object.entries(message).filter(([k]) => k !== 'plural').map(([, v]) => v as string);
const keys = Object.keys(en) as MessageKey[];

describe('catalog completeness', () => {
  it.each(Object.keys(CATALOGS) as (keyof typeof CATALOGS)[])('%s has exactly the reference keys', language => {
    expect(Object.keys(CATALOGS[language]).sort()).toEqual([...keys].sort());
  });
  it.each(Object.keys(CATALOGS) as (keyof typeof CATALOGS)[])('%s keeps every placeholder and uses only its plural categories', language => {
    const categories = new Set(new Intl.PluralRules(language).resolvedOptions().pluralCategories);
    for (const key of keys) {
      const message: Message = CATALOGS[language][key];
      for (const form of forms(message)) {
        expect(form.trim(), `${language} ${key}`).not.toBe('');
        expect(placeholders(form), `${language} ${key}: ${form}`).toEqual(placeholders(sourceText(key)));
      }
      if (typeof message !== 'string') {
        expect(Number.isInteger(message.plural) && message.plural >= 0, `${language} ${key}`).toBe(true);
        for (const category of Object.keys(message).filter(k => k !== 'plural')) expect(categories.has(category as Intl.LDMLPluralRule), `${language} ${key}: ${category}`).toBe(true);
      }
    }
  });
  it('writes Korean in Hangul without particles that depend on an inserted word', () => {
    for (const key of keys) for (const form of forms(CATALOGS.ko[key])) {
      // The language setting's search keywords list every language's own name.
      if (key !== 'language 多语言 中文 英文 english') expect(form, key).not.toMatch(/\p{Script=Han}/u);
      expect(form, key).not.toMatch(/\{\d+\}(?:을|를|이|가|은|는|와|과|으로|로)(?![가-힣])/u);
    }
  });
  it('writes Traditional Chinese in Traditional characters and Taiwan punctuation', () => {
    // The Simplified forms used by the source keys that no Traditional text in
    // the catalogue uses. A source string pasted in untranslated, or converted
    // only in part, contains some of them.
    const simplified = /[与丢两个临为么义于产仅从们会传侧偿储关内写冲决况减击刚删别办务动势协单压参双发变叠后吗启员响唤围图坏块墙声处备复够夹实宽对导将尝带帧帮并广应废开异弃弹强当录径态总惯戏户执扫扬护报拟拢择挡损换据数断无旧时显暂术机权条来构标栏样检欢欧没浅测溃滚满灵点热状环现电画畅监盖盘码确碍离积称稳签简篓紧约级纸线组细经结给络绝统继绪续缓编缩网脑脱节范获蓝虚补装观触计认议记许设访证诊试话询该详语误请读调谢败质贴资赞赠踪车转轮软载辅辑输边达过运还这进远连迟迹选邻采释针钟钮销锁错键长闭问闲间随隐静页项须顿预频题颜风饰馈驱验骤麦]/u;
    // Tags listed on purpose in the language setting's search keywords.
    const allowed: { [key: string]: RegExp } = { 'language 多语言 中文 英文 english': /语言/g };
    for (const key of keys) for (const form of forms(CATALOGS['zh-Hant'][key])) {
      expect(form.replace(allowed[key] ?? /$^/, ''), key).not.toMatch(simplified);
      expect(form, key).not.toMatch(/[“”‘’]/);
    }
  });
  it('gives Traditional Chinese its own wording for platform terms', () => {
    setLanguage('zh-Hant');
    expect([tr('设置'), tr('剪贴板'), tr('鼠标'), tr('屏幕'), tr('文件提供服务'), tr('卸载'), tr('快捷键')])
      .toEqual(['設定', '剪貼簿', '滑鼠', '螢幕', '檔案提供者', '解除安裝', '快速鍵']);
    expect(tr('没有找到与“{0}”相关的设置', 'x')).toBe('找不到與「x」相關的設定');
  });
  it('writes Portuguese without leftover source text and with typographic quotes', () => {
    for (const key of keys) for (const form of forms(CATALOGS['pt-BR'][key])) {
      // The language setting's search keywords list every language's own name.
      if (key !== 'language 多语言 中文 英文 english') expect(form, key).not.toMatch(/[\p{Script=Han}「」：；，。、]/u);
      expect(form, key).not.toMatch(/["']/);
      // European Portuguese terms; the catalogue is Brazilian.
      expect(form, key).not.toMatch(/\b(?:ecrã|ficheiro|utilizador|rato|definições|transferir)\b/i);
    }
  });
  it('translates Japanese instead of reusing the Chinese source', () => {
    // Identical Han words in both languages.
    const same = new Set(['音量', '管理', '警告', '保存', '最小化', '最大化', '{0} 秒前', '（{0}）', '、', '中', '高']);
    for (const key of keys) {
      const message = CATALOGS.ja[key];
      if (typeof message === 'string' && /\p{Script=Han}/u.test(key) && !same.has(message)) expect(message, key).not.toBe(sourceText(key));
    }
  });
});

describe.each(['en', 'zh-Hans', 'zh-Hant', 'ja', 'ko', 'pt-BR'] as const)('counted messages in %s', language => {
  it.each([0, 1, 2, 1.5])('agrees with a count of %s', count => {
    setLanguage(language);
    const plural = count === 1 ? '' : 's';
    const expected = {
      en: [`Latency ${count} millisecond${plural}`, `${count} second${plural} ago`, `minute${plural}`, `${count} operation${plural} ${count === 1 ? 'is' : 'are'} still pending and will be interrupted.`],
      'zh-Hans': [`延迟 ${count} 毫秒`, `${count} 秒前`, '分钟', `还有 ${count} 项操作未完成，退出会中断它们。`],
      'zh-Hant': [`延遲 ${count} 毫秒`, `${count} 秒前`, '分鐘', `還有 ${count} 項操作未完成，結束會中斷它們。`],
      ja: [`遅延 ${count} ミリ秒`, `${count} 秒前`, '分', `完了していない操作が ${count} 件あります。終了すると中断されます。`],
      // Portuguese counts 0 and fractions below 2 as singular.
      'pt-BR': count < 2
        ? [`Latência de ${count} milissegundo`, `há ${count} s`, 'minuto', `Há ${count} operação em andamento, que será interrompida.`]
        : [`Latência de ${count} milissegundos`, `há ${count} s`, 'minutos', `Há ${count} operações em andamento, que serão interrompidas.`],
      ko: [`지연 시간 ${count}밀리초`, `${count}초 전`, '분', `완료되지 않은 작업이 ${count}개 있습니다. 종료하면 중단됩니다.`],
    }[language];
    expect([tr('延迟 {0} 毫秒', count), tr('{0} 秒前', count), tr('分钟', count), tr('还有 {0} 项操作未完成，退出会中断它们。', count)]).toEqual(expected);
  });
  it('keeps measurement symbols invariant', () => {
    setLanguage(language);
    for (const count of [0, 1, 2]) expect(tr('{0}，在线，延迟 {1} ms', 'Remote', count)).toMatch(new RegExp(`Remote.*${count} ?ms$`));
  });
  it('shows the context-free source text and its translation', () => {
    setLanguage(language);
    expect(tr('state|关闭')).toBe({ en: 'Off', 'zh-Hans': '关闭', 'zh-Hant': '關閉', ja: 'オフ', ko: '끔', 'pt-BR': 'Desativado' }[language]);
  });
});

it('does not interpret placeholders inside interpolated device names', () => {
  setLanguage('en');
  expect(tr('{0} {1} 毫秒', '{1}', 1)).toBe('{1} 1 millisecond');
});

it('formats numbers, lists and language names for the active language', () => {
  setLanguage('en');
  expect(formatNumber(1234.5, { maximumFractionDigits: 1 })).toBe('1,234.5');
  expect(formatList(['A', 'B', 'C'])).toBe('A, B, and C');
  expect(languageName('ja')).toBe('Japanese');
  setLanguage('ja');
  expect(formatList(['A', 'B', 'C'])).toBe('A、B、C');
  expect(languageName('ko')).toBe('韓国語');
  setLanguage('zh-Hant');
  expect(formatList(['A', 'B', 'C'])).toBe('A、B和C');
  expect(languageName('ja')).toBe('日文');
  setLanguage('pt-BR');
  expect(formatNumber(1234.5, { maximumFractionDigits: 1 })).toBe('1.234,5');
  expect(formatList(['A', 'B', 'C'])).toBe('A, B e C');
  expect(languageName('ja')).toBe('japonês');
});

it('formats fixed decimals with the separator of the active language and no grouping', () => {
  setLanguage('en');
  expect([formatFixed(1, 2), formatFixed(1234.56, 1)]).toEqual(['1.00', '1234.6']);
  setLanguage('pt-BR');
  expect([formatFixed(1, 2), formatFixed(1234.56, 1)]).toEqual(['1,00', '1234,6']);
});

it('lists every language under its own name, with a secondary name only when it differs', () => {
  expect(LANGUAGES.map(l => l.autonym)).toEqual(['简体中文', '繁體中文', 'English', '日本語', '한국어', 'Português (Brasil)']);
  setLanguage('ko');
  expect(LANGUAGES.map(secondaryName)).toEqual(['중국어(간체)', '중국어(번체)', '영어', '일본어', undefined, '포르투갈어(브라질)']);
  setLanguage('zh-Hant');
  expect(LANGUAGES.map(secondaryName)).toEqual(['簡體中文', undefined, '英文', '日文', '韓文', '葡萄牙文（巴西）']);
  setLanguage('pt-BR');
  expect(LANGUAGES.map(secondaryName).at(-1)).toBeUndefined();
});
