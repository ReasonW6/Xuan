<div align="center">

<img src="docs/images/logo.png" width="104" alt="Xuan 的图标">

# Xuan

**Windows 11 的剪贴板历史工具**

复制过的文字、图片和文件，随时找回来，再用一次。

[![最新版本](https://img.shields.io/github/v/release/ReasonW6/Xuan?label=%E7%89%88%E6%9C%AC&color=6898d8)](https://github.com/ReasonW6/Xuan/releases/latest)
[![Windows 11 22H2 或更高版本](https://img.shields.io/badge/Windows%2011-22H2%2B-6898d8)](#安装)
[![用 Rust 编写](https://img.shields.io/badge/Rust-2024-d8956f)](Cargo.toml)
[![MIT 许可证](https://img.shields.io/github/license/ReasonW6/Xuan?label=%E8%AE%B8%E5%8F%AF&color=7fb88a)](LICENSE)

[**下载**](https://github.com/ReasonW6/Xuan/releases/latest) · [功能](#功能) · [快捷键](#快捷键) · [数据与隐私](#数据与隐私) · [构建](#构建)

<br>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/hero-dark.webp">
  <img src="docs/images/hero-light.webp" width="880" alt="左边是列出文本、图片、表格和链接的面板，右边是一张表格的预览">
</picture>

</div>

<br>

- **轻巧**：安装包 1.4 MB，后台约占 3 MB 内存，空闲时不使用 CPU。用系统自带的绘图接口绘制，不含浏览器内核。
- **迅速**：按下快捷键，面板在 0.1 秒内出现。
- **私密**：历史加密保存在本机，只有当前 Windows 账户能读取。
- **好看**：WinUI、云母、亚克力和液态玻璃材质，支持浅色和深色。

## 功能

### 一眼看清复制了什么

记录文本、富文本、图片和文件，显示来源应用，重复内容自动合并。代码会着色，从 Excel 或网页复制的表格仍显示为表格，链接带有网站图标，颜色值直接显示颜色，图文混排的内容在预览中连图片一起显示。复制的图片文件会保存内容，原文件被清理后仍能粘贴。

<img src="docs/images/preview.webp" width="880" alt="代码、颜色和图片的预览">

### 打几个字母就能找到

打开面板直接打字，可以用拼音搜索中文。也可以按类型、来源应用、分组和标签筛选。搜到之后按 `Ctrl+G`，就能回到条目原来的位置，看看前后还复制了什么。

<img src="docs/images/search.webp" width="880" alt="动画：输入 gzjh 找到“工作计划”，打开预览，再回到条目原来的位置">

### 先修改，再粘贴

历史中的文本、链接和图片都可以修改。图片可以裁剪、旋转、标注和打马赛克，不用再打开别的软件。

<img src="docs/images/edit.webp" width="880" alt="在面板中给图片打马赛克，并画上箭头和方框">

### 整理好，一起用

选择多个条目，一起粘贴、整理或删除，也可以直接拖进别的窗口。常用的内容可以收藏、置顶或放进分组，还可以打上彩色标签。

<img src="docs/images/organize.webp" width="880" alt="左边选择了三个条目，右边正在给条目打标签">

### 换上喜欢的材质

默认的 WinUI 与 Windows 11 自带的应用风格一致，跟随系统主题色；液态玻璃实时折射下面的画面。每种材质的浓度都可以调节。

<img src="docs/images/materials.webp" width="880" alt="左边是浅色的外观设置，右边是深色的液态玻璃面板">

### 还有这些

- **顺序粘贴**：连续复制几项，再用 `Alt+V` 依次粘贴
- **固定面板**：固定后不会自动关闭，可以连续粘贴；面板可以拖动和缩放，并记住大小
- **备份**：用密码把历史备份成一个文件，换电脑或重装系统后可以恢复
- **排除应用**：不记录指定应用中复制的内容，也可以随时暂停记录
- **隐藏托盘图标**：之后用快捷键或再次运行 Xuan 打开面板

## 安装

1. 在[发行版页面](https://github.com/ReasonW6/Xuan/releases/latest)下载 `xuan-<版本>-setup.exe` 并运行。默认装在当前用户的文件夹里，不需要管理员权限。
2. 首次启动时，选择用 `Win+V` 还是 `Ctrl+Alt+V` 打开面板。

需要 Windows 11 22H2 或更高版本，界面为简体中文。更新时直接运行新版本的安装包，历史和设置会保留。

> [!NOTE]
> 安装包没有数字签名，Windows 可能提示“已保护你的电脑”。确认文件来自本仓库的发行版页面后，单击“更多信息 → 仍要运行”。

## 快捷键

| 按键 | 作用 |
|---|---|
| `Win+V` | 打开或关闭面板，需要在首次启动或设置中开启 |
| `Ctrl+Alt+V` | 打开或关闭面板，可修改 |
| `Alt+V` | 顺序粘贴，可修改 |

<details>
<summary><b>面板中的全部按键</b></summary>

<br>

| 按键 | 作用 |
|---|---|
| 直接打字 | 搜索 |
| `↑` `↓` | 选择 |
| `←` `→` | 切换类型、分组和标签（搜索框为空时），在设置中切换选项卡 |
| `Enter` / `Shift+Enter` | 粘贴 / 粘贴为纯文本 |
| `Ctrl+1` ～ `Ctrl+9` | 粘贴第几条可见的条目 |
| `Tab` | 预览 |
| `←` `→` 或 `Shift`+滚轮 | 预览中左右移动较宽的表格 |
| `Ctrl`+单击、`Shift`+单击、`Shift+↑` `Shift+↓` | 选择多个条目 |
| `Ctrl+A` | 选择全部条目（搜索框为空时） |
| `Ctrl+G` | 查看前后的条目 |
| `Ctrl+E` | 修改 |
| `Ctrl+D` | 收藏 |
| `Ctrl+P` | 置顶 |
| `Ctrl+T` | 打标签 |
| `Delete` / `Ctrl+Z` | 删除 / 撤销删除 |
| 菜单键或 `Shift+F10` | 打开条目的菜单 |
| `Esc` | 取消选择，或关闭 |

</details>

## 数据与隐私

- **保存在本机**：历史和设置在安装目录的 `data` 文件夹里；装在 `Program Files` 时在 `%LOCALAPPDATA%\Xuan`。可以在设置中更改位置。
- **只为显示图标和图片联网**：网站图标向链接所在的网站获取；复制的内容带有网页图片时（包括 Markdown 中写的图片网址），打开预览才向图片所在的网站下载。两项都可以在设置中关闭，除此之外不联网。
- **记得备份**：密钥由 Windows 账户保护，重装系统或换电脑后无法打开旧历史。请先在“设置 → 系统”中备份，备份的文件用你设置的密码加密，可以在任何电脑上恢复。

## 构建

需要 Rust（MSVC 工具链）、Windows SDK，制作安装包还需要 [NSIS](https://nsis.sourceforge.io) 3。

```powershell
cargo test
.\installer\build.ps1    # 生成 dist\xuan-<版本>-setup.exe；makensis 不在 PATH 中时用 -MakeNsis 指定
```

想了解更多：[方案](docs/spec.md) · [术语](GLOSSARY.md) · [技术决策](docs/adr)

## 许可

Xuan 使用 [MIT 许可证](LICENSE)。

液态玻璃的着色器和动效移植自 [Liquid Glass UI](https://github.com/bilalgursen/liquid-glass)，拼音数据来自 [pinyin-data](https://github.com/mozillazg/pinyin-data)，两者的许可见 [LICENSES.md](LICENSES.md)。
