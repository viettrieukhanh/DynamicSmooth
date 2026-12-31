<div align="center">

<img src="package/content/Assets/logo.png" width="88" alt="Vellun logo">

# Vellun

**Dynamic Island & Liquid Glass Dock tiếng Việt cho Windows 11 — xây dựng từ PixelPerch và Smooth.**

[![Latest release](https://img.shields.io/github/v/release/viettrieukhanh/Vellun)](https://github.com/viettrieukhanh/Vellun/releases/latest)
[![Licence: MIT](https://img.shields.io/badge/licence-MIT-blue)](LICENSE)
![Windows 11](https://img.shields.io/badge/Windows-11-0078D4)

### [⬇ Tải Vellun-Setup.exe](https://github.com/viettrieukhanh/Vellun/releases/latest/download/Vellun-Setup.exe)

</div>

**Vellun** là bản phối hợp gọn nhẹ bằng Rust thuần cho Windows 11 (`~30–35 MB` Private RAM, 1 tệp chạy duy nhất không cần cài thêm thư viện ngoài), mang lại thanh nổi **Dynamic Island** kính mờ ở mép trên và **Dock kính 2 đảo** thay thế taskbar Windows.

## Nguồn gốc & Bản quyền

Vellun được xây dựng dựa trên sự kết hợp giữa hai dự án mã nguồn mở Rust trên Windows 11:

* **[PixelPerch](https://github.com/Rover1218/PixelPerch)** *(tác giả Rover1218 — giấy phép MIT)*:
  - Nền tảng kiến trúc gốc Rust + Win32 + `Windows.UI.Composition` + `Direct2D`.
  - Thanh nổi Dynamic Island, Dock thay thế taskbar, các thẻ chức năng (Nhạc, Ghi chú, Khay tệp, Công cụ, Clipboard, Thông báo, Điều khiển nhanh) và trình tự cài đặt một tệp duy nhất.
* **[Smooth](https://github.com/fursonek/smooth)** *(tác giả fursonek — các mô-đun `motion`, `shapes`, `compose` mở theo giấy phép MIT / Apache-2.0)*:
  - Ngôn ngữ thiết kế **Liquid Glass 3 lớp** (tint gradient 2 sắc độ, viền vector GPU `ShapeVisual`, bóng đổ mềm 2 tầng `CompositionNineGridBrush`).
  - Bộ máy **spring giải tích** bảo toàn vận tốc khi ngắt giữa chừng (`Nảy` / `Êm`), hiệu ứng chạm (`Click Bloom`, `Lift`, `App Hop`) và tối ưu RAM bằng **`WARP`** (`~25–33 MB` Private RAM).
  - Cảm hứng các tiện ích hàng ngày: sao chép mã OTP 1-click, Clipboard `Win+V`, chỉnh âm lượng từng app (Volume Mixer), kéo-thả cửa sổ từ Live Preview, Watchdog tách rời, ảnh đại diện thông báo (`wpndatabase.db`), và theo dõi hạn mức AI Agent.

## Tính năng chính

* **Dynamic Island (tiếng Việt):** Tự thu gọn thành viên thuốc đồng hồ + ngày + chỉ báo trạng thái, mở rộng khi rê chuột gồm 8 thẻ:
  1. **Nhạc:** Điều khiển phát nhạc, thanh tua và bìa album theo màu chủ đạo.
  2. **AI Agent:** Theo dõi hạn mức tài khoản, ước tính tốc độ dùng & cảnh báo sắp hết.
  3. **Ghi chú:** Ghi chú nhanh có gõ tiếng Việt Telex, tự lưu cục bộ.
  4. **Khay tệp (Shelf):** Kéo-thả tệp tạm vào thanh nổi để mang sang cửa sổ khác.
  5. **Công cụ:** Chụp ảnh màn hình vùng chọn/cửa sổ, chuyển đổi định dạng tệp.
  6. **Clipboard (`Win+V`):** Lịch sử sao chép chữ & ảnh, ghim, tìm kiếm, dán trực tiếp bằng bàn phím.
  7. **Thông báo:** Đồng bộ thông báo Windows, lọc mã OTP 1-click và ảnh đại diện.
  8. **Điều khiển nhanh:** Âm lượng tổng + từng ứng dụng (Mixer), độ sáng, Wi-Fi, Bluetooth, Night Light.
* **Dock kính 2 đảo:** Tách cụm ứng dụng & khay hệ thống, phóng to icon theo trỏ chuột (`lens`), nhấp nháy hổ phách khi app cần chú ý, nảy icon khi mở app, xem trước & kéo di chuyển cửa sổ sang màn hình khác, `Shift + Chuột phải` khay hệ thống để đóng tiến trình.
* **Tiết kiệm RAM & an toàn:** Chạy WARP cho lớp vẽ D2D (`~25–33 MB` Private RAM), có tiến trình Watchdog độc lập tự khôi phục taskbar Windows gốc khi thoát hoặc gặp sự cố.

## Cài đặt & Gỡ cài đặt

1. Tải `Vellun-Setup.exe` (hoặc giải nén `Vellun-vX.Y.Z-Setup.zip`) ở trang [Releases](https://github.com/viettrieukhanh/Vellun/releases/latest).
2. Mở tệp cài đặt. Nếu Windows SmartScreen hiện cảnh báo tệp chưa ký số, chọn **More info (Thông tin thêm) → Run anyway (Vẫn chạy)**.
3. Chọn thư mục cài đặt (mặc định `%LOCALAPPDATA%\Programs\PixelPerch` để tương thích dữ liệu/cập nhật mượt) và bấm **Cài đặt**.
4. **Gỡ cài đặt:** Vào *Windows Settings → Apps → Installed apps → Vellun → Uninstall* (tự động khôi phục lại thanh taskbar Windows gốc).

## Phím tắt mặc định

| Phím tắt | Chức năng |
| :--- | :--- |
| `Win+V` (hoặc `Ctrl+Shift+V`) | Mở Clipboard nhanh |
| `Ctrl+PrintScreen` | Chụp ảnh màn hình (kéo chọn vùng hoặc bấm chọn cửa sổ) |
| `Win+1` … `Win+9` | Mở / chuyển nhanh ứng dụng trên Dock |

## Tự biên dịch từ mã nguồn

Yêu cầu: Windows 11 (x64), Rust toolchain và MSVC Build Tools + Windows SDK.

```powershell
cargo test --quiet
cargo build --release
```

## Giấy phép & Ghi công

Mã nguồn phát hành theo giấy phép **MIT** (xem [LICENSE](LICENSE)).  
**Copyright (c) 2026 Rover1218 (PixelPerch)** · **Copyright (c) 2026 viettrieukhanh (Vellun)**.  
Kế thừa nền tảng từ [PixelPerch](https://github.com/Rover1218/PixelPerch) (MIT) và áp dụng thiết kế/ý tưởng từ các thành phần MIT/Apache-2.0 của [Smooth](https://github.com/fursonek/smooth).
