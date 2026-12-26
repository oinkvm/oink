import { readFileSync } from 'node:fs';
import { expect, it } from 'vitest';
import { BLOCKED_STROKE } from './cornerBlock';

it('keeps selection rings on the shared shape and contrast tokens', () => {
  const css = readFileSync(new URL('../app.css', import.meta.url), 'utf8');
  for (const selector of ['.scr__selection', '.scr__group-border']) {
    const rule = css.slice(css.indexOf(selector + ' {')).split('}')[0];
    expect(rule).toMatch(/corner-shape:\s*var\(--ok-corner\)/);
    expect(rule).toMatch(/--ok-shape:\s*var\(--ok-corner\)/);
    expect(rule).toMatch(/box-shadow:[^;]*var\(--ok-well\)[^;]*var\(--ok-accent\)/);
  }
});

it('draws blocked edges in the red token at a width that does not follow the zoom', () => {
  const css = readFileSync(new URL('../app.css', import.meta.url), 'utf8');
  const rule = css.slice(css.indexOf('.scr__blocked path {')).split('}')[0];
  expect(rule).toMatch(/stroke:\s*var\(--ok-danger\)/);
  expect(rule).toMatch(new RegExp(`stroke-width:\\s*${BLOCKED_STROKE}(?!\\d)`));
});
