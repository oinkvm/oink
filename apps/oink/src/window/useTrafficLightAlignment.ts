import { useEffect, useState } from 'react';
import type { RefObject } from 'react';
import { shell } from '../api/client';
import { inTauri } from '../api/transport';

const OVERLAY = '[aria-modal="true"], dialog[open], .ok-popup, .ok-float';

// Reserve the full column of each control, including the hidden placeholder
// for AppKit's traffic lights. A touch must never start on a button and then
// become a window drag by moving into the blank part of the titlebar.
export function titleTouchLayout(bar: HTMLElement) {
  if (bar.closest('[inert], [data-maximized]') || document.querySelector(OVERLAY)) return null;
  const { top, bottom } = bar.getBoundingClientRect();
  const blocked = Array.from(bar.children)
    .filter(child => !child.matches('.win__title-center:not([data-shown])'))
    .map(child => child.getBoundingClientRect())
    .filter(rect => rect.right > rect.left)
    .map(rect => [rect.left, rect.right]);
  return { width: window.innerWidth, top, bottom, blocked };
}

/** Follow the native control centre, including the shell's transparent gutter. */
export function useTrafficLightAlignment(bar: RefObject<HTMLElement | null>): number {
  const [offset, setOffset] = useState(0);
  useEffect(() => {
    if (!inTauri || !bar.current) return;
    const touch = '__OINK_TITLE_TOUCH__' in window;
    let disposed = false, frame = 0, revision = 0;
    const update = () => {
      const current = ++revision;
      cancelAnimationFrame(frame);
      // Measure after the WebView and its CSS gutter respond to native resize.
      frame = requestAnimationFrame(() => {
        if (!bar.current) return;
        void shell.titlebarCenter(touch ? titleTouchLayout(bar.current) : null).then(center => {
          if (disposed || current !== revision || !bar.current) return;
          const rect = bar.current.getBoundingClientRect();
          setOffset(center === null ? 0 : center - rect.top - rect.height / 2);
        }).catch(() => { /* The window may be closing; keep its current alignment. */ });
      });
    };
    const observer = new ResizeObserver(update);
    const observeControls = () => {
      observer.disconnect();
      if (!bar.current) return;
      observer.observe(bar.current);
      if (touch) for (const control of bar.current.children) observer.observe(control);
    };
    observeControls();
    const controls = new MutationObserver(changes => {
      if (changes.some(change => change.type === 'childList')) observeControls();
      update();
    });
    if (touch) controls.observe(bar.current, { childList: true, subtree: true, attributes: true, attributeFilter: ['data-shown'] });
    // A modal can cover the bar without changing its size.
    const modals = new MutationObserver(changes => {
      if (changes.some(change => change.type === 'attributes' ||
          [...change.addedNodes, ...change.removedNodes].some(node => node instanceof Element &&
            (node.matches(OVERLAY) || node.querySelector(OVERLAY))))) update();
    });
    if (touch) modals.observe(document.body, { childList: true, subtree: true, attributes: true, attributeFilter: ['aria-modal', 'open', 'inert', 'data-maximized'] });
    window.addEventListener('resize', update);
    window.addEventListener('focus', update);
    update();
    return () => {
      disposed = true;
      cancelAnimationFrame(frame);
      observer.disconnect();
      controls.disconnect();
      modals.disconnect();
      window.removeEventListener('resize', update);
      window.removeEventListener('focus', update);
    };
  }, [bar]);
  return offset;
}
