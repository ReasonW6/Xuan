# AGENTS.md

本文件为在此仓库中工作的编码代理（Claude Code、Codex 等）提供指引。

Xuan 是 Windows 11 的剪贴板历史工具：Rust 2024 + `windows` crate，直接用 Win32、Direct2D 和 DirectWrite 绘制，没有 WebView，也没有界面框架。

- 行为以 [docs/spec.md](docs/spec.md) 为准，改动行为时同步更新它，以及 [README.md](README.md) 的功能列表和快捷键表。
- 术语以 [GLOSSARY.md](GLOSSARY.md) 为准，界面文字和文档不使用其中 _Avoid_ 的说法。
- 架构决策在 [docs/adr](docs/adr)。

## 命令

```powershell
cargo test                              # 全部测试
cargo test menus_never_cover            # 名称包含这段文字的测试
cargo clippy --all-targets              # 应当没有警告
cargo fmt
.\installer\build.ps1                   # 发布构建并生成 dist\xuan-<版本>-setup.exe；makensis 不在 PATH 中时加 -MakeNsis <路径>
```

需要 MSVC 工具链和 Windows SDK（`build.rs` 用资源编译器嵌入图标和清单）。版本号在 `Cargo.toml` 和 `Cargo.lock` 中，安装包从 `Cargo.toml` 读取。

### 单独运行面板

不带参数启动时，如果已经有一个 Xuan 在后台运行，新进程只会叫它打开面板，看到的不是刚编译的版本。要看开发中的面板，直接启动面板进程，并指向单独的文件夹：

```powershell
.\target\debug\xuan.exe --panel --install=<测试文件夹> --trace=<日志文件>
```

- 历史和设置在 `<测试文件夹>\data`，不影响已安装版本的数据。但设置中的 `Win+V`、开机启动和管理员模式改的是真实的系统设置。
- `--trace` 记录启动各阶段的耗时，并让面板在失去焦点时保持打开。
- 这样启动的面板会取得键盘焦点；在其中单击条目会真的写入系统剪贴板。

## 架构

### 进程

同一个 `xuan.exe` 按参数扮演不同角色（`arguments.rs`、`main.rs`）：

- **后台进程**（`daemon.rs`）常驻，负责快捷键、托盘和启动面板。`recorder.rs` 有两个线程：一个在收到通知后立即取出剪贴板内容，另一个依次完成记录和顺序粘贴，这样耗时的图片不会让下一次复制丢失。内存占用是主要目标（见 spec），因此不要在这里加载面板用的 Direct3D 和 Direct2D，光标旁的提示用 GDI 绘制（`hint.rs`），做完一项工作后归还内存（`recorder.rs` 的 `release_memory`）。Windows 会在本进程中保留一份从剪贴板读取或写入的数据：读取的到再次打开剪贴板时才释放，写入的到所有者窗口销毁时才释放，所以写入用临时窗口（`clipboard::Owner`）。
- **面板进程**（`--panel`，`ui/`）每次唤出时新建，关闭即退出，用 WARP 软件渲染。原因和实测数据见 [ADR 0002](docs/adr/0002-panel-process-software-rendering.md)。启动速度是主要目标：`ui::run` 把慢的步骤并行（与窗口无关的绘图对象在 `canvas::Tools` 中，由单独的线程创建，界面线程同时打开历史并准备首帧的图片），并在取得焦点之前先显示首帧。
- 管理员模式下，后台进程是 `C:\Program Files\Xuan Admin` 中的副本，由计划任务启动，`--install` 指回安装目录。因此程序所在的文件夹和安装目录不一定相同，查找数据要用 `Arguments::home()`。更新后的旧副本由 `system::start_installed` 换成新版本，不能带着管理员权限启动安装目录里的程序，见 [ADR 0003](docs/adr/0003-protected-copy-for-admin-mode.md)。

管理员模式下，Windows 会拦下普通权限的程序发给 Xuan 窗口的消息，包括资源管理器和系统设置的广播（`TaskbarCreated`、`WM_SETTINGCHANGE`）。要接收的消息都要用 `ChangeWindowMessageFilterEx` 放行，见 `daemon.rs` 的 `open_to_messages` 和 `ui/mod.rs` 的 `create_window`。

进程之间没有共享状态，只通过数据库和窗口消息（`system.rs` 顶部的常量）配合：后台写入历史后向面板发 `REFRESH`，面板保存设置后向后台发 `RELOAD`，出现之后用 `READ_FORMATS` 让后台读取上一次复制还缺的格式，读写剪贴板前等它读完（`system::complete_last_copy`）。读取时来源应用可能忙几秒，所以不能更早，否则面板取光标位置时要等它。后台读写历史、新建历史和搬动数据文件夹时持有 `STORE_LOCK`；不能丢失的工作用 `Lock::wait` 一直等，有人在等结果的用 `Lock::acquire`，等不到就报错。后台写入很大的内容时会持有很久，所以面板打开已有的历史不等这个锁，`Store::open` 也就不能对已有的历史写入任何东西，否则会等 SQLite 的写锁。

### 历史

`clipboard::Content` 是剪贴板内容的原样，`into_entry` 把它变成 `store::NewEntry`，`Content::load` 再从历史还原用于粘贴。

- `Kind` 是条目的类型，`Format` 是它的各份数据（`payload` 表），`Hue` 是标签的颜色。它们的数值写在数据库里，只能新增，不能改动已有的值。
- 复制内容、来源、分组名等都用 `crypt.rs` 加密后存入，密钥由 DPAPI 保护，所以不能用 SQL 搜索内容；搜索在面板的内存中进行。
- 是否合并由内容的带密钥指纹决定（`Key::fingerprint`，存在 `entry.hash`，唯一）。算法不能改变，否则旧历史不再合并。历史中已有的图片不重新编码（`clipboard::Draft`），已有的文本不重写。
- 超过 1 MB 的数据在 `part` 表中分段加密，读取用 `Store::payload`，或用 `Store::read_parts` 逐段处理，见 [ADR 0005](docs/adr/0005-large-content-in-parts.md)。处理大内容时不要多留一份拷贝：内存占用以剪贴板中数据的 2 倍为限，用 `src/bench.rs` 中的基准测试检查。
- 备份（`store/backup.rs`）就是一份历史，只多一张 `backup` 表，里面是用密码加密的历史密钥，见 [ADR 0009](docs/adr/0009-backup-with-a-password.md)。新增的表或 `Format` 要考虑是否随备份写出和恢复；写进 `entry` 的指纹由 `Content::stored_fingerprint` 按新的密钥重新计算，要和 `into_entry` 一致。
- 数据库没有迁移机制，表结构只有 `CREATE TABLE IF NOT EXISTS`。

- 来源在收到剪贴板通知时由 `daemon.rs` 的 `source_program` 判断，因为写入剪贴板的辅助程序可能随即退出。很多工具借用剪贴板粘贴后会放回原来的内容，这不是复制。判断规则都在 `trail.rs` 中：`Trail` 记住剪贴板上最近出现过的内容的指纹，包括没有读到的、不记录的（`Seen::is_left_out`）、启动时已有的（`Job::Found`）和 Xuan 自己写的（面板用 `WRITTEN` 告诉后台）。`recorder.rs` 的监听线程只如实上报每次变化，不在那里判断。后台应用（`Place::Behind`）也不会成为已有条目的来源。

### 面板

- 窗口过程只把消息放进 `EVENTS` 队列，随后由 `App::handle` 依次处理，避免 Windows 回调时重入。
- 界面是即时模式：`App::draw` 每帧重新说出全部内容，控件在绘制时用 `on_click(区域, Action)` 登记自己可以点击的位置，后画的在上层。没有控件树，状态都在 `App` 中。`Canvas` 只把这些记成 `Step`（`record.rs`），和上一帧比较后只重画变化的区域，没有变化就不提交。因此新增的绘制方法要通过 `add` 登记，并给出它可能改变的区域；结果由 `a_frame_that_is_only_drawn_where_it_changes_looks_like_a_new_one` 检查。`App` 的方法按页面分在 `list.rs`、`preview.rs`、`edit.rs`、`options.rs` 和 `overlay.rs`，标签的菜单在 `tags.rs`。打开期间会变化的菜单用 `Contents` 说明内容，改动后调用 `refresh_menu`。
- 动画值按名称保存在 `Motion` 中，绘制时取当前值；没有动画也没有变化时不绘制。`approach` 把 2 以内的值按 1/256 取整，这样淡入淡出的末尾不用重画。要移动很远的东西直接用像素表示，不要用 0 到 1 的比例。
- 液态玻璃（`Material::Glass`）的样子由 `glass.hlsl` 决定。只有一块屏幕时，面板本身由 `scene.rs` 整块画在单独的一层上，中间和边缘来自 `magnifier.rs` 取得的同一张画面，所以不会有先后：下面变化时由线程画，面板移动、改变大小或颜色时由界面线程当场画，见 [ADR 0008](docs/adr/0008-glass-painted-as-a-whole.md)。做不到时（`App::paints_glass`）才由系统的合成器模糊和着色（`blur.rs`），只有弯曲的边缘由 `live.rs` 的线程画；下面关于合成器和读回的约束只与这时有关。合成器要等界面线程处理消息时才提交，所以画完一帧后要先处理消息再等待，否则模糊会晚一帧；面板上的控件、菜单、提示消息和它荡开的波纹由 `optics.rs` 在处理器上画，`glass.rs` 负责读写画布。着色器只在测试中运行（`shades.rs`），用来核对。控件的玻璃样式和触感在 `liquid.rs`，截取屏幕和阴影在 `desktop.rs`。玻璃折射它之前画的内容，所以绘制顺序会影响结果；下面只有面板的玻璃用 `still_glass`，不变时不重画。见 [ADR 0004](docs/adr/0004-liquid-glass-on-a-desktop-picture.md) 和 [ADR 0007](docs/adr/0007-only-draw-what-changes.md)。
- 界面坐标是与缩放无关的像素。`scale` 只用于换算窗口大小、对齐到实际像素，以及按显示大小准备图片。
- 界面线程处理一次输入不超过 16 毫秒，用 `src/ui/bench.rs` 中的基准测试检查。读取磁盘、网络路径、系统图标和很大的内容等慢操作交给 `loader.rs` 的线程，结果以 `Loaded` 返回。这些线程用 `Archive` 自己打开历史，搬动数据文件夹时要先等它们读完。返回时条目可能已被修改、删除或合并，使用前要检查；图片、文件图标和“已失效”的请求和结果带同一个编号（`App::ticket`），编号不再有人等待的结果直接丢弃。大图和长文本逐个读取，文件图标、访问网络驱动器和保存图片各用单独的线程，都不会让其他请求等待。
- 预览中的长文本由 `flow.rs` 分块排版，只排到需要的地方，只画看得见的块。各种文字样式的行高固定，所以分块和整份排版逐像素相同；新增样式也要保持这一点。
- 正文中的图片也是 `flow.rs` 的块（`Plate`），由 `figures.rs` 说明在哪里、怎样取得，在 `loader.rs` 的线程中查找和解码。高度要等找到才知道，这时 `Flow::settle` 重新排列，并返回看见的内容移动了多少，滚动位置随之调整。同一个条目重新载入时，文字、复制时间和大小都没变就沿用原来的 `Flow`；否则格式可能不同，用 `Flow::go_on_from` 只接过网页图片，本机文件和 RTF 里的重新查找。
- 搜索分两步：预览文字在 `App::choose_shown` 中当场匹配；比预览长的文本由 `search.rs` 的线程查找，每帧最多等它 8 毫秒，没查完时先沿用上一次搜索的结果（`Hit::is_guess`）。
- 拼音搜索在 `pinyin.rs`，字的读音由 `build.rs` 从 `pinyin` 库压成几张表，运行时不依赖它。用拼音找到的条目，在 `App::terms_in` 中换成内容里真正的文字，所以标记和定位的代码不用知道拼音。
- 多选在 `several.rs`：`App::marked` 是已选的条目，单击的含义由 `App::meaning_of` 决定。要拖出或一起粘贴的内容先由 `App::bundle` 说明，再由 `Bundle::load` 读取，拖出时在 `loader.rs` 的线程中进行，读完时鼠标还按着才开始拖。`clipboard::drag` 会一直等到松开鼠标，期间的消息照常进队列。没有原文件的图片，以及和文件一起拖出的文本，由 `lend.rs` 写成临时文件，写了之后用 `LENT` 告诉后台到时删除；取消拖动或读取失败时由 `lend::Lent` 立即删除，其他情况都要调用 `Gathered::keep`，因为有些应用收下了也不说；面板结束前由 `lend::end` 删除还没有交出的。
- 为绘制准备的排版和图片放在 `Recent` 中，太多时只丢掉当前这一帧没有用到的。
- `live.rs` 的 `Painter` 和 `optics.rs` 的 `Glass` 都在处理器上画玻璃，要和 `glass.hlsl` 的 `lens` 和 `lean` 一致；改动着色器或玻璃的参数后运行 `without_shaders`（三个测试）。发布构建为体积优化，不会自动向量化，所以这里手写 SSE2；小函数和闭包也不会内联，所以 `optics.rs` 最里层的计算用宏。玻璃的形状（`optics::Shape`）不能依赖下面的内容，因为它在读回画布之前算好，并留给下一帧用。
- 面板下面的画面从自己的面板读回（`Painter::look_through`）：屏幕上看到的减去画上去的。因此提交新内容或移动面板之前要用 `Watch::forget_page` 告诉它，之后再用 `show_page`；面板隐藏或缩小之前要用 `Watch::stop`，否则没有面板的画面会被当成面板透出来的。这个线程的优先级较低，界面线程不能等它：像素在它看的时候借给它（`live::Page`），锁里不做费时的事。
- 合成器会模糊面板背后的一切，读回时也看得到，所以阴影（`desktop.rs` 的 `Shadow`）不能伸到面板下面，面板打开和关闭时按它当时的大小挖去。
- 条目看起来像什么（代码、表格、颜色、链接、图片等）由 `look.rs` 判断，比 `Kind` 更细。表格的识别和绘制在 `table.rs`，从 HTML 取出单元格在 `html.rs`。
- WinUI 材质（`Material::Fluent`）的颜色和控件在 `fluent.rs`，数值取自 WinUI 3 的 `Common_themeresources_any.xaml`，主题色从注册表读取。它的图标来自系统字体，由 `Canvas::set_fluent` 切换，`icons.rs` 的 `symbols` 是对照表：新增图标时两边都要给出，没有合适的就返回 `None`，用自己画的。`Theme::subtle` 和 `Theme::lit` 是鼠标所在处的底色和图标颜色，不要用 `tinted` 和 `accent` 代替。
- 设置只存改动过的项，所以改变默认值会影响没有改过它的老用户。材质的默认值只给初次使用的人，做法见 `Settings::load` 和 `save_changes`。
- 只有 `sites.rs` 联网，只为获取网站图标和预览中的网页图片，约束见 [ADR 0006](docs/adr/0006-site-icons-from-the-sites.md) 和 [ADR 0010](docs/adr/0010-pictures-in-a-copied-text.md)。测试中不联网。只有面板用得到的系统库在 `build.rs` 中设为延迟加载。

## 约定

- 代码、注释和提交信息用英文，界面文字、错误信息和文档用中文。
- 注释说明原因或不明显的约束。测试名是完整的陈述，如 `menus_never_cover_their_button`。
- 测试接触剪贴板时用 `win::with_private_clipboard`，需要文件夹时用 `win::test_dir`，不要碰用户的剪贴板和历史。
