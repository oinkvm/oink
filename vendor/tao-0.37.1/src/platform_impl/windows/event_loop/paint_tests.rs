// SPDX-License-Identifier: Apache-2.0

use super::*;

#[test]
fn nested_target_paint_leaves_completion_to_the_outer_flush() {
  let target = create_event_target_window::<()>();
  assert_ne!(target, HWND::default());
  let runner = Rc::new(EventLoopRunner::<()>::new(target, 0));
  let _sender = insert_event_target_window_data(target, runner.clone());
  let completions = Rc::new(Cell::new(0));
  let count = completions.clone();
  // SAFETY: this thread owns the hidden target, runner and handler. Wait does
  // not need a timer thread. Only the target receives these paint messages.
  unsafe {
    runner.set_event_handler(move |event, flow| {
      *flow = ControlFlow::Wait;
      if matches!(event, Event::RedrawEventsCleared) {
        count.set(count.get() + 1);
      }
    });
    runner.poll();
    assert!(flush_paint_messages(None, &runner));
    assert!(runner.redrawing() && !runner.should_buffer());
    let _ = SendMessageW(target, WM_PAINT, None, None);
    assert!(runner.take_panic_error().is_ok());
    assert!(runner.redrawing());
    assert_eq!(completions.get(), 0);
    runner.redraw_events_cleared();
    assert_eq!(completions.get(), 1);

    // The next non-nested paint must still finish its own batch.
    runner.poll();
    let _ = SendMessageW(target, WM_PAINT, None, None);
    assert!(runner.take_panic_error().is_ok());
    assert!(!runner.handling_events());
    assert_eq!(completions.get(), 2);
    runner.reset_runner();
    DestroyWindow(target).unwrap();
  }
}
