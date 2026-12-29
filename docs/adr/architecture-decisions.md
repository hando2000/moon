# Các quyết định kiến trúc ADR-01–37

Bản sao các mục ADR từ `moon-program/architecture/02a-system-design-review-permission.md`, `02b-system-design-theme-notify-provider.md` và `02c-system-design-onboarding-moonbar-i18n-nfr.md`. Mục 5.3 được giữ để làm rõ tham chiếu của ADR-20. ADR-21 đến ADR-37 là các quyết định cho Moon Studio, chốt ngày 28/12/2026, trước khi viết code.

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

### Moon Studio

Studio đi từ một tin nhắn tới nhánh đã merge bằng nhiều agent CLI: Main Agent nhận việc, mỗi thread là một việc, mỗi thread đi qua vài Studio (Build, Test, Release và các Studio khác), và người dùng quyết định ở card. Các số đo dưới đây chạy trên Linux với Claude Code 2.1.358 và Codex 0.180.0; mọi hành vi trên macOS còn phải đo.

**ADR-21 · Main Agent là một lượt CLI ngắn cho mỗi tin nhắn**
- Phương án: (a) một cuộc trò chuyện CLI dài cho cả project; (b) mỗi tin một lượt CLI mới, Moon dựng ngữ cảnh từ database; (c) gọi thẳng API của hãng.
- Chọn (b). Lượt đó không có công cụ nào của CLI, chỉ có các công cụ của Moon, nên giới hạn việc nằm ở chỗ công cụ không tồn tại chứ không ở lời dặn. Ngữ cảnh gồm luật, các card đang mở, bảng thread rút gọn, 20 tin gần nhất và tin mới. (a) làm ngữ cảnh phình dần. (c) cần API key.
- Câu hỏi về code là một lượt chạy riêng chỉ có công cụ đọc, không tạo thread. CLI qua ACP không làm Main Agent vì không tắt được công cụ có sẵn **[suy đoán]**.
- Hệ quả: mỗi tin trả lại chi phí khởi động CLI, và Main Agent không nhớ gì ngoài 20 tin cùng dữ liệu có cấu trúc. Nếu p90 quá 12 giây thì giữ sẵn một tiến trình đã khởi động cho tin kế tiếp.

**ADR-22 · Một agent run là một tiến trình CLI; session là dữ liệu của Moon**
- Phương án: (a) một CLI cho cả session, các vai là subagent; (b) một tiến trình cho mỗi agent run; (c) một tiến trình cho mỗi vai, giữ sống suốt session.
- Chọn (b). Các vai có thể ở hai CLI khác nhau nên (a) không đủ. Người kiểm có ngữ cảnh riêng mà không phải làm gì thêm. Pause, đổi model, hết hạn mức và crash dùng chung một cách xử lý: bỏ tiến trình, giữ dữ liệu.
- Hệ quả: agent sau đọc lại code agent trước đã đọc, tốn token; nó chỉ biết những gì agent trước đã ghi ra.

**ADR-23 · SQLite riêng cho Studio, file `.md` vào repo khi merge**
- Phương án: (a) file thuần trong `.moon/`; (b) bảng trong `AppDatabase`; (c) file SQLite riêng.
- Chọn (c): `<data_dir>/studio/studio.sqlite`, schema ở `agents/studio_core/src/schema.sql`, đường dẫn ở `store::Layout`. (b) dời file hỏng sang bản backup rồi tạo cái trống, hoặc lặng lẽ chạy trong bộ nhớ: chấp nhận được với vị trí cửa sổ, không chấp nhận được với việc đang làm dở. Studio không mở được database thì báo lỗi và không bật.
- Tài liệu của thread nằm trong database theo từng version; khi merge, bản cuối vào `docs/studio/<NN>-<slug>/` cùng code. Cấu hình và lệnh đã duyệt cũng ở database, nên repo không mang theo thứ gì có hiệu lực.
- Hệ quả: `synchronous = FULL` làm mỗi lần ghi chậm hơn vài mili giây; đổi máy thì mất chat và recording.

**ADR-24 · Ba lớp quyền: sandbox của CLI, gate cho từng lần chạy, Moon là bên commit**
- Lớp 1, hệ điều hành: `RunProfile` bật sandbox của chính CLI, cắt mạng, khóa `.git` và cấm đọc chỗ kín. Danh sách chỗ kín lấy từ `Surroundings::unreadable` của `agent_sandbox`. CLI không nhốt được lệnh thì `run_profile_support` nói ra và nó không được giao việc ghi file.
- Lớp 2, `StudioGate`: một `PermissionGate` đưa vào qua `RunControls::permission_gate` của từng lần chạy, không đăng ký vào `PERMISSION_GATE_SERVICE` để Orbit không đổi hành vi. Bảng quyết định là hàm thuần `studio_core::policy::decide`.
- Lớp 3, soát diff: agent không commit. Sau mỗi agent run Moon xem diff thật, phân loại file rồi tự commit. File chạy ở nơi khác (CI, hook, build script) hoặc cấu hình agent thì mở một card hỏi giữ hay trả lại. Câu hỏi đến sau khi agent làm xong, vì không phải CLI nào cũng hỏi trước khi sửa file trong worktree.
- Khi chép ra khỏi hay ghi vào nơi agent ghi được, Moon chỉ nhận file thường có đường dẫn thật nằm trong thư mục đó và không đi qua symlink.
- Bỏ: bọc cả CLI bằng sandbox của Moon (CLI cần mạng và thư mục riêng của nó, và lệnh của nó sẽ là sandbox lồng sandbox); container (nặng, phải cài thêm).
- Hệ quả: lệnh trong sandbox đọc được các file ngoài danh sách chỗ kín mà không hỏi, vì toolchain nằm rải khắp máy. Moon phụ thuộc vào cờ của hai CLI đổi nhanh, nên adapter phải kiểm phiên bản.

**ADR-25 · Mỗi thread một worktree mới, theo `git.worktree_directory`**
- Chọn: tên `studio-<NN>-<slug>`, tính bằng `path_for_new_linked_worktree`. Tạo trước step đầu tiên cần code, xóa sau khi merge, hết Undo hoặc để sau.
- Bỏ: đặt trong data dir (trên macOS đường dẫn có khoảng trắng, nhiều công cụ build vỡ); dùng lại worktree cũ (file rác của thread trước lọt vào bằng chứng của thread sau).
- Hệ quả: mỗi thread cài lại thư viện, có thể vài phút và vài GB.

**ADR-26 · Studio không đi qua SessionDirectory của Orbit**
- Chọn: `studio_engine` gọi thẳng `Harness::run`. Phần chung duy nhất là một bộ đếm trong `agent_spi`, với trần `agent_chat.max_concurrent_sessions`. Studio mở thêm khi `orbit + studio < trần` và `studio < trần - 1`, nên luôn còn một chỗ cho Orbit; trần là 1 thì Studio chạy một agent khi Orbit rảnh.
- Lý do: directory là khái niệm chat (composer, tiêu điểm, danh sách); đưa session của Studio vào thì mọi nơi đọc danh sách phải lọc chúng ra.
- Hệ quả: Studio tự nối sự kiện của harness với log và trạng thái.

**ADR-27 · `RunProfile`: một chỗ cho vai, công cụ, sandbox và môi trường**
- Chọn: thêm `RunRequest::profile` và `Harness::run_profile_support()`. Orbit gửi `None` nên không đổi gì. Vai, luật và skill vào bằng `--append-system-prompt` ở Claude Code, `developerInstructions` ở Codex, khối `<instructions>` đầu prompt với CLI qua ACP; không bao giờ là file trong project.
- Bỏ: nhét vào `agent_options`. Đó là map tự do, CLI không hiểu thì bỏ qua trong im lặng và lần chạy không bị nhốt. Với profile, adapter làm không đủ thì phải từ chối chạy.
- Hệ quả: mọi chỗ dựng `RunRequest` thêm một dòng, và `RunRequest` biết thêm một khái niệm chỉ Studio dùng.

**ADR-28 · Agent trả kết quả bằng công cụ `finish`**
- Phương án: (a) công cụ MCP; (b) schema đầu ra của từng CLI; (c) đọc chữ cuối cùng.
- Chọn (a), dự phòng (c). Mỗi agent run có một MCP server stdio tên `moon`: chính file chạy của Moon ở chế độ `--studio-tools <socket>`, chỉ chuyển tiếp về Moon qua Unix socket. `finish` kiểm tham số ngay và trả lỗi để agent tự sửa trong cùng lượt; quên gọi thì Moon nhắc một lần. (b) không có ở ACP và chỉ kiểm khi lượt đã xong.
- File bàn giao đi trong chính lời gọi `finish`, nên agent viết tài liệu không cần quyền ghi file. Schema phẳng, không `oneOf`, để mọi CLI đều nhận.
- Hệ quả: thêm một chế độ dòng lệnh và một giao thức nhỏ; socket được bảo vệ bằng mã bí mật của từng lần chạy.

**ADR-29 · Merge bằng plumbing, đưa vào bằng fast-forward**
- Gate đòi nhánh thread đã chứa base, nên merge không có conflict. Các bước: (1) kiểm lại gate; (2) `git commit-tree` tạo merge commit `M`, chưa đổi gì với người dùng; (3) ghi `merge_journal`; (4) `git update-ref` khi không bản làm việc nào mở base branch, còn không thì `git merge --ff-only M` trong bản đó, và git tự từ chối khi thay đổi chưa commit trùng file sắp ghi; (5) xóa journal rồi dọn.
- Khôi phục sau khi chết giữa bước 4: ref đã là `M` thì hoàn tất. Chưa thì xem từng file khác nhau giữa base cũ và `M`: bản cũ, bản mới, thiếu, hoặc là phần đầu của bản mới là dấu vết của git bị ngắt, đưa về base cũ rồi làm lại. Nội dung khác là của người dùng: không ghi đè, mở lại Ready card. Thử giết git 200 lần trong repo 5.000 file, luật này khôi phục đúng cả 200; bỏ luật "thiếu hoặc là phần đầu" thì hỏng.
- Git chạy ngoài sandbox trên thư mục agent vừa ghi, nên thư mục đó không được chọn git chạy chương trình gì: luôn có `--git-dir` và `--work-tree` tường minh; luôn đặt `core.hooksPath=/dev/null`, `core.fsmonitor=false`, `submodule.recurse=false`; và tìm `.git` lạ bằng cách đi trên đĩa trước khi gọi git.
- Hook `pre-commit` và `commit-msg` của repo chạy trong `agent_sandbox` ở cuối step viết code. Đầu nhánh của thread đã xóa được giữ 30 ngày ở `refs/moon-studio/deleted/`.
- Hệ quả: Moon giữ một quy tắc khôi phục riêng cùng test giết tiến trình cho nó.

**ADR-30 · Hình trong `ux.md` là cây thành phần**
- Đề xuất: khối mã `wireframe` chứa JSON gồm khoảng mười loại thành phần, GPUI vẽ bằng một tông trung tính. So với SVG do agent vẽ và mermaid: sửa một nút không phải vẽ lại cả hình, diff đọc được, không chạy code tùy ý.
- Còn phải thử trước khi làm. Không định dạng nào đủ tốt thì `ux.md` chỉ mô tả bằng chữ.

**ADR-31 · Recording là chuỗi khung JPEG có mốc thời gian**
- Phương án: (a) WebM và một bộ giải mã; (b) MP4 và AVFoundation; (c) khung JPEG từ Playwright kèm chỉ mục thời gian.
- Chọn (c), giữ thêm `demo.webm` để mở bằng app khác. `surface` của GPUI chỉ nhận `CVPixelBuffer` trên macOS nên (b) không thử được trên Linux; (a) cần thêm thư viện C. Với (c), tua là tra chỉ mục và một part là một khoảng trong mảng.
- Hệ quả: nặng hơn WebM khoảng tám lần, giới hạn 15 khung mỗi giây và 50 MB, không có âm thanh.

**ADR-32 · Agent viết kịch bản, Moon mở app, chạy và quay**
- Chọn: QA viết một module JavaScript xuất ra `parts`, mỗi part một requirement. Công cụ `run_in_app` mở app từ worktree với port, dữ liệu và sandbox riêng, chạy kịch bản bằng Playwright, chụp ảnh sau mỗi part rồi tắt app. Mốc của part do runner ghi, không do agent khai.
- Lý do: sandbox của CLI chặn cả loopback nên agent không tự mở app được; quay lại chỉ là chạy lại kịch bản, không tốn token; không còn server nào bị bỏ lại.
- Hệ quả: kéo theo Node, Playwright và một trình duyệt, tải lần đầu khoảng 150 đến 200 MB nếu máy không có Chrome.

**ADR-33 · Sau crash thì chạy lại step, không nối lại CLI**
- Chọn: agent run đang chạy thành `Lost`, thread thành `Paused`. Resume tạo agent run mới cho đúng step đó với thư mục đang có. Step đã xong không chạy lại. Đổi CLI giữa chừng đi cùng đường này, nên chỉ có một đường để test.
- Không để tiến trình sót lại: mọi tiến trình con mang `MOON_STUDIO_INSTANCE` và `MOON_STUDIO_RUN`; một tiến trình `--studio-reaper` giữ đầu đọc của một pipe và giết chúng khi Moon chết. Lúc khởi động Moon dọn một lần nữa.
- Hệ quả: mất phần suy nghĩ của lượt dở, tối đa một step.

**ADR-34 · Ba crate: `studio_core`, `studio_engine`, `plugin_studio`**
- `studio_core` là thư viện thường: kiểu, máy trạng thái, chính sách, SQLite, cấu hình, prompt; không phụ thuộc trực tiếp vào gpui, tokio hay crate nào để chạm tiến trình và mạng. `studio_engine` (host) chạy agent, tool server, git, recorder; không có UI và không phụ thuộc `workspace`. `plugin_studio` (plugin) là màn hình và đăng ký, không có logic nghiệp vụ.
- Gộp hai crate đầu thì test máy trạng thái phải build gpui; gộp hai crate sau thì mỗi lần test engine kéo theo `workspace` và `editor`.
- Hệ quả: ba `Cargo.toml` và một lớp `pub` giữa chúng.

**ADR-35 · Studio là một lớp dưới title bar**
- Phương án: (a) workspace item trong pane; (b) cửa sổ riêng như Home; (c) lớp thay toàn bộ phần dưới title bar.
- Chọn (c), đăng ký qua `workspace_spi` theo khuôn của edge rail. Dock và pane vẫn sống nên đổi lại không phải dựng gì; title bar có nút `Code | Studio` khi có ít nhất một lớp. (a) đặt sidebar của Studio trong pane và bị đóng nhầm như một tab; (b) tách khỏi title bar và status bar dùng chung.
- Hệ quả: sửa `workspace.rs` và `title_bar.rs`, hai file hay conflict.

**ADR-36 · Moon Bar hỏi provider nào đang dùng được**
- Chọn: thêm `is_active` có thân mặc định `true` vào `MoonBarProvider`, và `provider_for_mode` lọc theo nó. Studio đăng ký provider cho mode Files và mode symbol, chỉ dùng được khi lớp Studio đang hiện.
- Hệ quả: provider đăng ký sau cùng thắng trong số đang dùng được.

**ADR-37 · Prompt và skill là file trong repo, có bộ thử riêng**
- Chọn: `agents/studio_core/assets/` chứa `defaults.json`, `prompts/worker.md`, `prompts/main_agent.md` và `skills/<tên>/SKILL.md`, nhúng vào file chạy lúc build. Người dùng sửa được vai, luật và instruction; `prompts/` thì không.
- Bộ thử nằm trong `agents/agent_eval`, chạy trên máy có CLI đã đăng nhập, lưu kết quả kèm phiên bản CLI, model và ngày. Sửa prompt hoặc skill thì nộp kết quả trước và sau.
- Hệ quả: kết quả model dao động nên mỗi bộ chạy ba lần và so trung vị.
