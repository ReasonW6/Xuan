# 剪贴板工具对比

2026-12-26 调研，对照 Xuan 0.9.1。其他工具的功能来自各自的 README、发布说明、官方文档和 issue，没有逐个安装试用；Xuan 的情况对照了 [spec](../spec.md) 和代码。

调研之后，Xuan 已经加上了备份和恢复、多选、拖出、按来源筛选、回到原位置和拼音搜索。下文仍是调研时的情况。

## 看了哪些

| 工具 | 平台 | 开源 | 星标 | 特点 |
|---|---|---|---|---|
| [Maccy](https://github.com/p0deje/Maccy) | macOS | 是 | 22.8k | 轻、以键盘为主 |
| [CopyQ](https://github.com/hluk/CopyQ) | Windows、macOS、Linux | 是 | 12.9k | 脚本和命令 |
| [EcoPaste](https://github.com/ayangweb/EcoPaste) | Windows、macOS、Linux | 是 | 7.8k | 按应用设规则、备份 |
| [Ditto](https://github.com/sabrogden/Ditto) | Windows | 是 | 7.7k | 老牌，特殊粘贴很多 |
| [TieZ](https://github.com/jimuzhe/tiez-clipboard) | Windows、macOS、Android | 是 | 3.2k | 同步、手机互传、贴图 |
| [CrossPaste](https://github.com/CrossPaste/crosspaste-desktop) | Windows、macOS、Linux | 是 | 2.8k | 局域网同步，3.0 改为原生界面 |
| [PasteBar](https://github.com/PasteBar/PasteBarApp) | Windows、macOS | 源码公开 | 2.2k | 常用片段、模板 |
| [Clippi](https://github.com/Ruszero01/clippi) | Windows、macOS | 是 | 0.5k | Rust 原生界面，和 Xuan 最像 |
| [Paste](https://pasteapp.io/help/paste-on-mac) | macOS、iOS | 否 | | 体验标杆 |
| [Raycast](https://manual.raycast.com/clipboard-history) | Windows、macOS | 否 | | 启动器自带 |
| [PastePal](https://indiegoodies.com/pastepal)、[CleanClip](https://cleanclip.cc/) | macOS | 否 | | 文字转换、粘贴队列 |
| [PowerToys 高级粘贴](https://learn.microsoft.com/en-us/windows/powertoys/advanced-paste) | Windows | 是 | | 转换格式后粘贴 |
| [Windows 自带](https://support.microsoft.com/en-us/windows/using-the-clipboard-30375039-ce71-9fe4-5b30-21b7aab6b13f) | Windows | 否 | | 25 条，每条最大 4 MB |

## Xuan 已经领先的

- **内存**：后台约 3 MB。CrossPaste 重写成原生后，在 Windows 上[自报空闲约 87 MB](https://github.com/CrossPaste/crosspaste-desktop#readme)；TieZ 有用户[反映 500 MB 上下](https://github.com/jimuzhe/tiez-clipboard/issues/183)。各家统计口径不同，只能看数量级。
- **默认加密**：CopyQ [默认不加密](https://copyq.readthedocs.io/en/latest/security.html)，Ditto 的加密请求（[#986](https://github.com/sabrogden/Ditto/issues/986)、[#171](https://github.com/sabrogden/Ditto/issues/171)）还开着。
- 查到的资料里，没有哪家提到能识别“借用剪贴板后放回原内容”，也没有哪家公布 50 MB 级内容的响应时间。
- 图片标注和打马赛克、表格显示、颜色的四种写法也属于较完整的一档。

所以差距主要在功能，不在性能。

## 他们有、Xuan 没有的

### 值得做

1. **备份和恢复。** 密钥由 Windows 账户保护，重装系统或换电脑后，收藏和分组也一起打不开，现在没有任何补救办法。EcoPaste 有带密码的备份，可合并或覆盖恢复；PasteBar、CrossPaste、Clippi 也有。Ditto 里“导出设置”是得票最多的请求（[#715](https://github.com/sabrogden/Ditto/issues/715)）。
2. **多选。** 选中几项后一起粘贴、删除、收藏或放进分组。Maccy 的 [#239](https://github.com/p0deje/Maccy/issues/239) 有 38 票，场景是把分散复制的地址拼成一段。Paste、CopyQ、Clippi 都有。顺序粘贴只能逐项粘贴，且只限当前轮次，代替不了它。
3. **拖出。** 把图片、文件或文字直接拖进聊天窗口或网页。[EcoPaste 1.0](https://github.com/ayangweb/EcoPaste/releases/tag/v1.0.0)、TieZ 1.0、Paste、PastePal 都有。Xuan 的代码里没有拖放。单击就粘贴，要先区分单击和拖动。
4. **搜索后回到原位置。** 记得“当时前后还复制了什么”时很有用：搜到一条，再看它在完整历史中的前后。Ditto 的 [#38](https://github.com/sabrogden/Ditto/issues/38) 有 10 票；Paste 在 2026 年 4 月[加入](https://pasteapp.io/updates)。Xuan 清空搜索时不保留位置。
5. **按来源和时间筛选。** Paste、PastePal 可以按应用筛选，Paste 还能按日期。Xuan 只能搜应用名称，结果排在最后一段。单击来源图标只看这个应用，是最省界面的做法。

### 小而实用

- **只复制，不粘贴。** 现在只有颜色值能单独复制。Raycast 用 `Ctrl+Enter`，Paste、TieZ 也有。
- **图片另存为文件。** EcoPaste 有。
- **粘贴前转换文字。** Ditto 有[二十多种](https://github.com/sabrogden/Ditto/blob/master/CP_Main.rc)，PastePal 有 50 多种。全做会很杂，值得考虑的只有去掉换行、去掉首尾空白、大小写。
- **按应用选择粘贴按键。** 有些程序不认 `Ctrl+V`。[Ditto](https://github.com/sabrogden/Ditto/wiki/Custom-Key-Strokes) 可以按应用设置，[TieZ 1.0](https://github.com/jimuzhe/tiez-clipboard/releases/tag/v1.0.0) 默认自动判断。Xuan 固定发送 `Ctrl+V`（`src/paste.rs`）。
- **拼音搜索。** Clippi 支持全拼和首字母，如 `gzjh` 找到“工作计划”。这样不用切换输入法。
- **删除最近一段时间的内容。** Raycast 可以选最近 5 分钟到 24 小时。Xuan 只能逐条删除或全部清空。
- **备注或名称。** TieZ、EcoPaste、CopyQ、Raycast、Paste 都有。Xuan 的标签已经能部分代替。

### 你已决定不做的

| 功能 | 看到的情况 | 建议 |
|---|---|---|
| 图片文字识别 | Raycast、Paste、Maccy、CrossPaste、Clippi 都有，是最普遍的一项。但 EcoPaste 因为[系统识别效果不佳](https://github.com/ayangweb/EcoPaste/issues/1152)移除了它 | 维持不做；想改主意时，先用自己的截图试系统接口的效果 |
| 同步 | EcoPaste 得票最多的请求（[#62](https://github.com/ayangweb/EcoPaste/issues/62)，8 票），TieZ 和 CrossPaste 以此为卖点；TieZ 也有多个同步出错的 issue | 维持不做，和“几乎不联网”冲突 |
| AI、供 AI 工具读取历史（MCP） | Paste、CrossPaste、Raycast 都有 | 维持不做 |
| 脚本和插件 | CopyQ、CrossPaste、ClipboardFusion 有 | 不建议，和简单的定位不符 |

## 他们有、Xuan 没有的优化

1. **尊重“不要记录”的标记。** 密码管理器会给内容加上[微软规定的标记](https://learn.microsoft.com/en-us/windows/win32/dataxchg/clipboard-formats)。[CopyQ](https://copyq.readthedocs.io/en/latest/security.html) 默认不记录，TieZ 1.0 也改成了这样，Ditto 有人[要求修复](https://github.com/sabrogden/Ditto/issues/1008)。Xuan 是有意全部记录的，但有个副作用：代码既不读也不写这些标记，所以从 Xuan 再次粘贴密码时标记已经丢失；如果 Windows 的剪贴板历史或云同步开着，按微软的文档，密码会被它们收走。这是从代码和文档推断的，没有实测。建议至少记住标记并在粘贴时写回，再加一个“不记录这类内容”的开关。
2. **不抢焦点。** Windows 自带的面板打开时，原窗口的输入框不失去焦点。Clippi 的快速窗口做到了，EcoPaste 因[微信粘贴失败](https://github.com/ayangweb/EcoPaste/issues/1094)也收到过请求。Xuan 会取得焦点再还回去。改动很大：要用键盘钩子接收按键，中文输入法也难处理，Clippi 为此在这个窗口里只支持拼音搜索。除非真的遇到粘贴失败，否则不做。
3. **投屏时隐藏。** Paste 可以让面板[不出现在屏幕共享和截图里](https://pasteapp.io/updates)。Xuan 已在截取桌面时用到同一个系统接口，加一个开关不难，但要验证和液态玻璃一起使用的效果。
4. **辅助功能。** Maccy 2.8 [支持了 VoiceOver](https://github.com/p0deje/Maccy/releases/tag/2.8.0)。Xuan 的界面是自己画的，没有提供辅助功能信息，讲述人读不到。自用影响不大，公开发布前应当考虑。
5. **自动更新、ARM64、代码签名。** EcoPaste 有前两项，Ditto 有后两项。仓库目前是私有的，等决定公开时再做。

## 建议的顺序

1. 备份和恢复：唯一关系到数据丢失的一项。
2. 标记的处理：改动小，补上隐私漏洞。
3. 多选，连同合并粘贴。
4. 拖出。
5. 查找：单击来源图标筛选、搜索后回到原位置、拼音。
6. 其余小功能按自己的使用习惯挑。

票数只反映各项目自己的用户，不能跨项目直接比较。

另外还看到 [Deck](https://github.com/yuzeguitarist/Deck)（macOS，1.6k 星标）。它的许可禁止用 Claude 处理其授权材料，所以没有纳入对比，也没有看它的源码。
