# Xuan

Windows 11 的剪贴板历史工具，用 Rust 和系统自带的绘图接口编写，不含浏览器内核。后台占用约 3 MB 内存，空闲时不使用 CPU。

- 记录文本、富文本、图片和文件，显示来源应用，重复内容自动合并
- 复制的图片文件按图片显示并保存内容，临时文件被清理后仍能粘贴
- 搜索、按类型筛选、收藏、置顶、分组
- 给条目打上彩色标签，颜色自动分配，也可以自己换；边打字边查找或新建标签
- 修改历史中的文本、链接和图片，图片可以裁剪、旋转、标注和打马赛克
- 从 Excel、网页等复制的表格显示为表格，代码着色，链接显示网站图标，颜色值、图片和文件也各有适合自己的显示方式
- 顺序粘贴：连续复制几项，再用 `Alt+V` 依次粘贴
- 面板可以用鼠标拖动和缩放，并记住大小；固定后不会自动关闭，可以连续粘贴
- 云母、云母 Alt、亚克力和液态玻璃材质，浓度可调，支持浅色和深色；液态玻璃实时折射下面的画面
- 历史加密保存在本机，只有当前 Windows 账户能读取；只为获取网站图标联网，可以关闭

需要 Windows 11 22H2 或更高版本。界面为简体中文。

## 快捷键

| 按键 | 作用 |
|---|---|
| `Win+V` | 打开或关闭面板，需要在首次启动或设置中开启 |
| `Ctrl+Alt+V` | 打开或关闭面板，可修改 |
| `Alt+V` | 顺序粘贴，可修改 |

面板中：

| 按键 | 作用 |
|---|---|
| 直接打字 | 搜索 |
| `↑` `↓` | 选择 |
| `←` `→` | 切换类型、分组和标签（搜索框为空时），在设置中切换选项卡 |
| `Enter` / `Shift+Enter` | 粘贴 / 粘贴为纯文本 |
| `Ctrl+1` ～ `Ctrl+9` | 粘贴第几条可见的条目 |
| `Tab` | 预览 |
| `←` `→` 或 `Shift`+滚轮 | 预览中左右移动较宽的表格 |
| `Ctrl+E` | 修改 |
| `Ctrl+D` | 收藏 |
| `Ctrl+P` | 置顶 |
| `Ctrl+T` | 打标签 |
| `Delete` / `Ctrl+Z` | 删除 / 撤销删除 |
| 菜单键或 `Shift+F10` | 打开条目的菜单 |
| `Esc` | 关闭 |

## 数据

历史和设置在安装目录的 `data` 文件夹里；装在 `Program Files` 时在 `%LOCALAPPDATA%\Xuan`。可以在设置中更改位置。密钥由 Windows 账户保护，重装系统或换电脑后无法打开旧历史。

## 构建

需要 Rust（MSVC 工具链）、Windows SDK，制作安装包还需要 [NSIS](https://nsis.sourceforge.io) 3。

```powershell
cargo test
.\installer\build.ps1    # 生成 dist\xuan-<版本>-setup.exe；makensis 不在 PATH 中时用 -MakeNsis 指定
```

方案见 [docs/spec.md](docs/spec.md)，术语见 [GLOSSARY.md](GLOSSARY.md)，技术决策见 [docs/adr](docs/adr)。

液态玻璃的着色器和动效移植自 [Liquid Glass UI](https://github.com/bilalgursen/liquid-glass)，许可见 [LICENSES.md](LICENSES.md)。
