# Các quyết định đã chốt

Bản sao Q1–Q25, D-26 và D-27 từ `moon-program/decisions/decision-log.md`.

| # | Chủ đề | Quyết định | Gói bị ảnh hưởng |
|---|---|---|---|
| Q1 | Agent ghi vào đâu | Agent ghi thẳng file thật; Moon giữ baseline nhiều lớp để Reject/Undo (ADR-01, ADR-02) | G02, G06, G15 |
| Q2 | Allowlist quyền | Moon giữ allowlist, theo project, lưu ngoài repo; mode quyền theo phiên | G06, G16 |
| Q3 | Mode quyền | UI chính chỉ có Ask / Edit / Agent; 7 PermissionMode cũ chỉ còn ở Settings › Agents › Advanced; luồng mặc định không dùng mode tự ghi của CLI | G06, G16, G25 |
| Q4 | Lệnh phá huỷ | Dùng danh sách 02a §2.5 có `classifier_version`; bắt buộc security review trước cổng D | G16 |
| Q5 | Phím bị đẩy ra | Binding agent chỉ thắng trong context hẹp (`agent_hunk`, `ReviewTab`, `ToolRow && approval`); G13 tự đề xuất bảng cho phần còn xung đột, reviewer duyệt | G13 |
| Q6 | Grok | Dùng kênh xAI chính thức tại thời điểm làm G36; nếu là API thì khoá qua `moon_credentials` | G36 |
| Q7 | Dời sang P1 | Dời ghost text AI, AC-06.2 (Switch provider mang tóm tắt), Open a sample project, VoiceOver cho editor/terminal, phủ VI toàn bộ. Không dời inline ⌘I và ghost diff (P0) | Cổng D/E |
| Q8 | Quá 4 phiên | Xếp hàng; subagent không tính; cấu hình `agent_chat.max_concurrent_sessions` | G32 |
| Q9 | Format on save | Bỏ qua format cho file còn hunk chờ duyệt (`agent_review.format_on_save_pending = "skip"`) | G30 |
| Q10 | Nhắc duyệt quyền | Cấu hình `agent_chat.approval_reminder_minutes` (mặc định 10, `null` = tắt); chỉ nhắc một lần | G29 |
| Q11 | Lưu dữ liệu review | Phiên đã quyết xong giữ 7 ngày; trần 500 MB | G15 |
| Q12 | Thư mục không phải git | Shadow file ≤ 2 MB, trần 200 MB, báo trước khi vượt | G15 |
| Q13 | Biến môi trường DeepSeek | `MOON_NATIVE_DEEPSEEK_API_KEY` chỉ có trong debug build | G04 |
| Q14 | Account slot | Migrate một lần sang Keychain | G04 |
| Q15 | Toast thứ 4 | Vào Notification center kèm chip "+1 in Notification center" | G24 |
| Q16 | Commit guard | Không có "Commit anyway" trong bản đầu | G30 |
| Q17 | Phạm vi Undo | Theo epoch: từ lúc mở Review tab của phiên tới khi app thoát | G22, G30 |
| Q18 | Extension và zed.dev | Tắt extension từ xa và mọi gọi zed.dev ngay ở G03 | G03, G44 |
| Q19 | Splash | Theo CR-21: hiện khi chưa usable sau 600 ms, không giữ quá usable + 240 ms, chỉ báo pha sau 1,2 s | G41 |
| Q20 | Máy tham chiếu NFR | Một Mac M1 cố định (self-hosted runner hoặc máy của Han); runner GitHub chỉ phát hiện hồi quy | G07, G45, cổng D/E |
| Q21 | Increase Contrast | Không tự chuyển Eclipse (`theme.follow_increase_contrast = false`); chỉ tăng seam `border.control` | G10 |
| Q22 | Token chưa có | Đặt trong `moon-extensions.json` có nguồn 07; designer gộp vào tokens.json sau | G01 |
| Q23 | Profile ở Onboarding | **Không còn áp dụng** do D-26 (bỏ profile, Onboarding không còn bước Profile) | G33 |
| Q24 | Cột file Review | 220 px | G30 |
| Q25 | BA spec lệch 07 | Theo 07; BA spec sửa cho khớp | G24, G29 |

### D-26 · Chỉ một mode mặc định, bỏ profile (2026-12-15, Han)

**Quyết định.** Moon không còn profile Minimal, Standard, Creator. Chỉ có một mode mặc định dùng chung, bật mọi feature group. KernelInspector chỉ bật trong debug build.

**Giữ nguyên.** `moon_kernel::RuntimeProfile` và `FeatureGroup` là một phần kiến trúc plugin (cách app chọn plugin nào chạy), nên vẫn giữ; app chỉ còn dựng một giá trị duy nhất. Remote server giữ cấu hình nhóm tính năng headless của riêng nó, vì đó không phải profile người dùng chọn.

**Bỏ.** Cờ `--profile`, biến `MOON_PROFILE`, file `config_dir/runtime_profile`, action `switch_runtime_profile` và `WelcomeProfileSwitcher`, Profile chip và popover, bước Profile trong Onboarding, fallback "Agents are off in Minimal", `StartRefused::MinimalProfile`, metric `startup.profile.<id>`.

**Hệ quả lên kế hoạch.** Thêm G09 (đợt 0) làm thay đổi code. Bỏ G39; BR-29 (hỏi trước khi restart khi còn phiên working) chuyển sang G44 cho restart cài update. UC-09 chỉ còn theme và settings; BR-28 và AC-09.1 bỏ. Onboarding còn 5 bước. Chi tiết: `architecture/ERRATA-01-single-mode.md`.

**Vì sao.** Ít đường code và ít ma trận kiểm thử hơn; NFR đo trên một cấu hình; trải nghiệm đơn giản hơn cho người dùng đầu.

### D-27 · Token 07 không nói thì lấy theo design/03 (2026-12-15, Han)

**Quyết định.** Bổ sung cho Q22: token Moon cần mà `design/07` không định nghĩa thì lấy giá trị từ `design/03-design-system.md`, riêng scrim thường lấy theo `design/06-review-round1.md` R12 (`surface.overlay` × 0.67). Mỗi mục trong `moon-extensions.json` ghi rõ nguồn (07, 03 hoặc 06 R12). 07 vẫn thắng khi có giá trị.

**Áp dụng ngay:** easing `drift` = `cubic-bezier(0.33, 0, 0.67, 1)`; `accent.human.pressed` Selene-500/700/400 và `accent.agent.pressed` Harvest-500/700/400 (N/D/E); Nocturne Translucent α ≥ 0.90.

**Gói bị ảnh hưởng:** G01, G10. Nguồn: BLK-G01-1, Han trả lời "ok" trong thread.

## D-28 · ADR-01..05 Accepted (2026-12-15)

ADR-01..05 chuyển Accepted sau spike G02 và review chéo. Bổ sung cho ADR-02, ADR-03, ADR-04 và rủi ro còn lại cho G15: xem `spikes/agent_changes/DESIGN.md`.
