# Privacy

Last changed: 31 December 2026. This document applies to **Vellun** (built on **PixelPerch** & **Smooth**).

**In short:** Vellun has no account, no advertising and no telemetry. Everything it stores stays inside its local `data\` folder on your PC.

## What the app uses on your PC

| What | What for | Kept |
|---|---|---|
| Clipboard history | Bảng nhớ tạm (`Win+V`) | Up to 200 items by default (configurable), until deleted; private copies are encrypted with Windows DPAPI |
| Windows notifications | Thông báo & OTP 1-click | Kept in memory only (avatar thumbnails cached by Windows in `wpndatabase.db`) |
| Media playback | Nhạc | Not saved |
| Notes | Ghi chú | Saved locally in `data\` until deleted |
| File shelf | Kệ tệp | Only file paths are stored; files are never copied or deleted |
| Screenshots & OCR | Công cụ | Saved in `data\screenshots` until deleted; OCR runs locally through `Windows.Media.Ocr` |
| AI agent hooks | Agent | Lifecycle hook events written locally by `agy` to `data\agent.json` |
| Wi-Fi list | Điều khiển nhanh | Read only when opened (Windows treats this as location access); not saved |

## What goes online

| Service | When | What it gets |
|---|---|---|
| GitHub Releases API (`api.github.com` / `github.com`) | Only when you click **Check for updates** | Release version query & download; exe integrity is verified against SHA-256 (`digest` or `.sha256` asset) |
| `agy usage --json` | Background when Agent tab / Dock AI ring is active (only if `agy` is installed) | Handled directly by your installed Antigravity CLI |

No cookies are stored, nothing is sold, and no third-party analytics run inside Vellun.
