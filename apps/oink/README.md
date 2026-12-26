# Oink desktop interface

The React interface uses [oink-ui](https://github.com/oinkvm/oink-ui) components.
The Tauri shell owns the main window and native Windows tray menu. The backend
owns the native macOS menu bar item. The two processes communicate through
`AgentApi` (`Request`, `Reply`, and `ApiEvent`) over local IPC. The backend owns
device discovery, pairing, input routing, clipboard sharing, and persisted state.

| Part | Location |
|---|---|
| React views, localization, and interface state | `src/` |
| Tauri windows, native menus, and backend process lifecycle | `src-tauri/` |
| Backend service and shared API | `../../crates/oink-agent/` |

From the repository root:

```bash
npm ci
npm run -w apps/oink dev        # Browser preview: http://127.0.0.1:1440
npm run -w apps/oink typecheck
npm run -w apps/oink test
npm run -w apps/oink build
```

Browser previews render the interface; native capabilities require the Tauri shell.
Use oink-ui components and `--ok-*` theme variables for shared styling, and add
interface text through `src/i18n/` for all supported languages.

## Main window behavior

- Removing a device during an individual screen drag cancels the drag and ends
  its projection immediately. The next drag starts with its own screen.
- A covered canvas ignores keyboard edits. Returning to the canvas keeps the
  selection editable even when the document body has focus.
- Add Device and the onboarding connection page read local addresses on each
  visit. After switching networks, reopen the page to see the new addresses.
- Dismissing a rejected package drop clears that attempt's error. An online
  download continues, and reopening the dialog shows its current status.
