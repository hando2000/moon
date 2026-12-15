# Các quyết định kiến trúc ADR-01–20

Bản sao các mục ADR từ `moon-program/architecture/02a-system-design-review-permission.md`, `02b-system-design-theme-notify-provider.md` và `02c-system-design-onboarding-moonbar-i18n-nfr.md`. Mục 5.3 được giữ để làm rõ tham chiếu của ADR-20.

### 1.11 ADR

**ADR-01 · Agent ghi file thật, Moon review sau** (đã chốt, Q1) — **Accepted** 2026-12-15 (sau spike G02, xem `spikes/agent_changes/DESIGN.md`)
- Bối cảnh: design muốn hunk hiện ngay trong buffer (AC-03.3) và agent chạy được `cargo test` trên thay đổi của mình.
- Phương án: (a) ghi file thật + baseline; (b) overlay/worktree tạm, Accept mới đổ vào; (c) git stash/commit checkpoint.
- Chọn (a). (b) làm CLI không thấy thay đổi của chính nó khi chạy lệnh, phải sửa hành vi từng CLI. (c) động vào git state của người dùng (stash, ref), dễ xung đột với thao tác git của người và vi phạm BR-14.
- Hệ quả: cần baseline đáng tin (ADR-02), cần commit guard (§1.8), Reject phải ghi đè file thật.

**ADR-02 · Baseline nhiều lớp với cổng trước khi ghi** — **Accepted** 2026-12-15 (sau spike G02, xem `spikes/agent_changes/DESIGN.md`)
- Phương án: (a) chỉ watcher FSEvents (đến sau khi ghi, mất nội dung cũ); (b) cổng quyền ghi + shadow đầu turn + git index; (c) APFS clonefile cả worktree mỗi turn.
- Chọn (b), giữ (c) làm dự phòng cho thư mục không phải git sau khi đo. (a) không dựng được B cho file dirty chưa mở.
- Rủi ro: CLI đổi flag/mode → test adapter bằng transcript ghi sẵn (G07, G25); thêm một round-trip mỗi lần ghi đầu file (ước lượng < 20 ms, **[suy đoán]**, đo trong G15).

**ADR-03 · Trạng thái suy ra từ (B, A, C) + nhật ký quyết định** — **Accepted** 2026-12-15 (sau spike G02, xem `spikes/agent_changes/DESIGN.md`)
- Phương án: (a) bản ghi hunk tường minh cập nhật theo sự kiện; (b) suy ra từ văn bản (kiểu `action_log` của Zed).
- Chọn (b): tự đúng khi người undo buffer, khi app crash giữa chừng, khi file đổi ngoài Moon. Chi phí: tính diff lại (dùng `BufferDiff` background, debounce 30 ms).

**ADR-04 · SQLite (sqlez) + blob content-addressed** — **Accepted** 2026-12-15 (sau spike G02, xem `spikes/agent_changes/DESIGN.md`)
- Phương án: (a) JSON một file mỗi phiên; (b) SQLite + blob; (c) git object store riêng.
- Chọn (b): giao dịch, truy vấn `pending_count` nhanh cho rail/Home, đã có `db` trong repo. (c) thêm phụ thuộc libgit2 vào đường nóng, không cần.

**ADR-05 · Tách host core và plugin reversible** — **Accepted** 2026-12-15 (sau spike G02, xem `spikes/agent_changes/DESIGN.md`)
- Phương án: (a) tất cả trong `agent_chat`; (b) một plugin `plugin_agent_review` chứa cả core; (c) core host `agent_changes` + plugin `plugin_agent_review`.
- Chọn (c). (a) làm `agent_chat` (34k dòng) phình thêm và mọi gói review tranh cùng vùng sửa. (b) làm `agent_chat`, `project_panel`, `git_ui`, adapter không dùng được tracker (R4, R5). Với (c), mọi plugin dùng `agent_changes` (host) qua service key, plugin review chỉ là UI + service provider.

### 2.7 ADR

**ADR-06 · Moon giữ allowlist, lưu ngoài repo, theo project** (Q2)
- Phương án: (a) chuyển "always" xuống từng CLI; (b) Moon giữ, theo người dùng; (c) Moon giữ, theo project, trong DB người dùng; (d) như (c) nhưng trong `.moon/` của repo.
- Chọn (c). (a) không nhất quán giữa provider và không thực thi được BR-12 đồng đều. (b) rule `cargo test` ở project này áp sang project khác, quá rộng. (d) repo lạ tự cấp quyền.

**ADR-07 · Khớp lệnh bằng tiền tố argv sau tokenize, lệnh ghép luôn hỏi**
- Phương án: (a) regex trên chuỗi; (b) tiền tố argv; (c) parser shell đầy đủ và cho phép lệnh ghép nếu mọi thành phần được phép.
- Chọn (b) cho bản đầu. (a) dễ bị lách bằng khoảng trắng, quote. (c) đúng hơn nhưng bề mặt tấn công lớn; xem lại ở P1.

### 1.6 ADR

**ADR-08 · `MoonColors` riêng, không nới `ThemeColors`.** Phương án: (a) thêm ~25 field vào `ThemeColors` + `ThemeColorField`; (b) struct riêng flatten trong `ThemeStyleContent`. Chọn (b): chỉ 4 điểm chạm vào code Zed (`ThemeStyleContent`, `ThemeStyles`, `refine_theme`, fallback), theme bên thứ ba vẫn đúng nhờ fallback (gap-theme §3.2).

**ADR-09 · Generator viết bằng Rust trong xtask.** Phương án: (a) giữ `data.py`/`gen.py` Python; (b) xtask Rust. Chọn (b): CI không cần Python, dùng chung serde type với `settings_content` để generator không sinh key sai. Chi phí: port `contrast.py` (vài chục dòng). Nếu G01 thấy port quá tốn thì giữ Python trong `tooling/design_tokens/` với `uv` khoá phiên bản; quyết định ghi trong ADR.

**ADR-10 · `LoopBudget` toàn cửa sổ.** Phương án: (a) mỗi component tự `with_max_fps(30)` và tự dừng; (b) bộ điều phối theo cửa sổ. Chọn (b): chỉ (b) đảm bảo "tối đa 2" và cho bộ đếm để kiểm NFR-05; (a) vẫn được dùng bên trong lease.

### 2.6 ADR

**ADR-11 · Hub hợp nhất với action GPUI thay closure.** Phương án: (a) giữ 3 cơ chế Zed, chỉ restyle; (b) hub mới, callback closure; (c) hub mới, action. Chọn (c): (a) không thực thi được BR-25 (không ai biết tổng số toast); (b) closure giữ tham chiếu vào code plugin đã tắt, vi phạm R8.

**ADR-12 (âm thanh) · `moon_audio` phát qua NSSound trong tiến trình.** Phương án: (a) giữ `afplay` (`agent_chat/src/notifications.rs:51-58`); (b) NSSound qua `gpui_macos`. Chọn (b): không spawn tiến trình, tôn trọng `com.apple.sound.uiaudio.enabled`, throttle được.

### 3.5 ADR

**ADR-13 · Hai state machine tách biệt.** Gộp làm một làm UI Onboarding phải hiểu `working`, còn Orbit phải hiểu `skipped`. Tách giúp G26 và G27 chạy song song (khác file, khác chủ).

**ADR-14 · Keychain qua API GPUI.** Phương án: (a) `security-framework` trực tiếp (Claude adapter đang dùng một phần); (b) API GPUI đã có nhưng chưa ai dùng. Chọn (b) cho key của Moon vì đã trừu tượng nền tảng và test được; (a) giữ cho việc đọc Keychain của chính Claude CLI.

### 1.3 ADR-15 · Onboarding là plugin one-way, đọc dữ liệu qua SPI

Phương án: (a) giữ crate thường, app đẩy dữ liệu vào global (kiểu `refresh_settings_agent_providers`); (b) plugin one-way đọc `provider_status(cx)`. Chọn (b) vì onboarding cần theo dõi thay đổi trạng thái liên tục (subscribe), và cách (a) đã cho thấy hạn chế (`start_agents` phải `cx.observe(...).detach()` ở `bootstrap.rs:608-611`). Nếu G06 thấy onboarding không cần phụ thuộc trực tiếp `moon_kernel` thì giữ crate thường, hành vi như nhau.

### 2.3 ADR-16 · Moon Bar là plugin, provider đăng ký qua `workspace_spi`

Phương án: (a) mở rộng `command_palette` (crate thường) thành Moon Bar; (b) crate mới ring plugin, provider registry trong host. Chọn (b): (a) không thể lấy symbol từ `project_symbols` (plugin) mà không vi phạm R4; (b) cho phép provider của plugin reversible (Ask) tự gỡ khi Agents tắt.

### 4.3 ADR-17 · Khoá bằng EN literal + ID tuỳ chọn, catalog sinh lúc build

Phương án: (a) chuyển toàn bộ sang ID (Fluent, gettext); (b) EN literal làm khoá + ID cho chuỗi design; (c) nạp `copy.csv` lúc chạy. Chọn (b) + build-time: không phải sửa 2.980 chỗ, không I/O lúc khởi động (NFR-01), không phụ thuộc gpui (giữ `ui_text` dùng được từ `agent_spi`, ring spi). Nhược điểm: không xử lý số nhiều phức tạp; tiếng Việt không có dạng số nhiều nên chấp nhận được cho EN/VI.

### 5.3 Máy đo và golden

- **Máy tham chiếu** cho ngưỡng tuyệt đối (NFR-01..05): một Mac M1 cố định (self-hosted runner hoặc máy của Han). Runner GitHub `macos-15` dùng để phát hiện hồi quy tương đối (so với baseline của chính runner), không dùng để kết luận đạt ngưỡng (Q20) **[suy đoán: runner là VM, số đo dao động]**.
- **Golden snapshot**: `design/renders/` là mockup của designer, không phải ảnh GPUI, nên so pixel với renders sẽ không bao giờ bằng 0. Đề xuất: visual test sinh ảnh từ app (`apps/desktop/src/visual_test_runner.rs`), Han duyệt bộ ảnh đầu tiên ở cổng B (so mắt với renders), sau đó ảnh đã duyệt thành golden; CI so golden với ngưỡng sai khác ≤ 0,5% pixel (perceptual) **[đề xuất ngưỡng]** (ADR-20).

### 5.4 ADR

**ADR-18 · Giữ tên `agent_chat`.** Phương án: đổi thành `plugin_orbit` cho khớp design. Không đổi: crate 34k dòng, mọi gói đợt 2–4 đều sửa nó; đổi tên tạo xung đột cho mọi worktree song song. Có thể đổi ở cuối (sau cổng E) nếu Han muốn.

**ADR-19 · Số đo chỉ cục bộ.** Không telemetry (đúng NFR-07). Hệ quả: số đo thật đến từ máy tham chiếu và từ máy người dùng chỉ để hiện "Starts in ~0.9s".

**ADR-20 · Golden do app sinh, renders chỉ để người duyệt.** Như §5.3.

