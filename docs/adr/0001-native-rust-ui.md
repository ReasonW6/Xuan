# 界面用 Rust 原生绘制，不用 WebView

程序要全天驻留后台，占用需接近零，同时以后要加入液态玻璃效果。我们用 Rust 直接调用 Win32、Direct2D/Direct3D 和 DirectComposition 绘制界面，接受控件、动效和输入法支持都要自己实现的代价。

## Considered Options

- **Tauri（WebView2）**：界面开发快得多。但被替代的 TieZ 正是这种架构，连同 6 个 WebView2 子进程实测占用约 223 MB 私有内存；而且 CSS 的 `backdrop-filter` 只能处理网页内部的内容，无法折射窗口背后的桌面，做不出真正的液态玻璃。
- **WinUI 3**：自带控件和可调的云母材质，但需要附带 Windows App SDK 运行时，后台占用更高。

## Consequences

系统没有"折射窗口背后内容"的接口。液态玻璃需要自己抓取桌面画面并用着色器折射，因此只能在面板可见时运行，且面板要从屏幕捕获中排除，开启该效果时面板不会出现在截图和录屏里。（后来改用桌面截图，没有这些限制，见 [ADR 0004](0004-liquid-glass-on-a-desktop-picture.md)。）
