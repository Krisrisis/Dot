# dot（小不点）

> 基于 [Nala](https://gitlab.com/volian/nala) 的 APT 包管理器前端，为 Debian / Ubuntu 系发行版提供更清晰、更快速、更可追溯的包管理体验。

**dot**（中文名“小不点”）是 [Nala](https://gitlab.com/volian/nala)（GPL-3.0）的衍生分支。dot 是 `libapt-pkg` 的命令行前端，基于 [`rust-apt`](https://gitlab.com/volian/rust-apt) 用 Rust 编写。它保持了 APT 的包管理语义，同时让包操作在提交更改前更易于检查；Rust 实现还提供结构化的命令解析器、类型化配置、便于 JSON 处理的内部模型，以及面向高信息量工作流的终端 UI。

## 项目状态

dot 源自 Nala 的 Rust 实现，活跃的应用代码位于 `src/`。原始 Python 实现及其 Poetry 元数据、旧翻译文件、RST 文档与截图归档在上游 [Nala 仓库](https://gitlab.com/volian/nala)，不属于本公开源码树。

## 特性

- 包发现命令：`list`、`search`、`show`、`policy`
- 依赖图分析：`dot tree <pkg>` 递归分析依赖图，展示安装状态、建议项、循环依赖与树统计；install/upgrade/remove 等事务步骤也包含依赖分析步骤
- 事务命令：`install`、`remove`、`purge`、`autoremove`、`autopurge`、`update`、`upgrade`
- 普通、安全与完整升级模式（`upgrade`、`safe-upgrade`、`full-upgrade`）
- 支持使用 glob 包名模式排除升级项
- 本地 `.deb` 安装与直接 URL 包获取
- 并行包下载器，支持按域名限制连接数
- 安装前对下载包进行哈希校验
- 通过 APT acquire 配置支持代理
- 事务摘要支持 full、simple、plain 与 TUI 视图
- 历史记录按条目保存为 JSON，支持查看、`undo`、`redo` 以及按条或全部清理
- 历史别名：`--alias <NAME>` 或 `[dot] alias` 可为事务记录真实别名，并在历史表的 `Alias` 列与详情中显示
- 通过 `dot fetch` 选择镜像，支持自动与交互式 TUI 模式
- 面向包信息、策略等视图的机器可读输出（`--machine` / JSON）
- TOML 配置：dot 行为、UI 模式、单位、Emoji 显示宽度、颜色模式与主题
- 15 种语言本地化：所有内置消息在各语言目录中均有条目；0.20.0 新增的后端与升级相关消息暂以英文回退，待后续翻译
- 0.20.0 新后端起点：Rust 重写 APT 能力层的第一阶段（源解析、`Packages` 索引解析、Debian 版本比较、`Release`/`InRelease` 解析与 SHA-256 校验、dpkg 状态库读取），提供 `auto` / `rust` / `legacy` 切换与回退，能力边界见下方「后端架构（0.20.0 起点）」章节
- `dot backend` 诊断命令：在真实系统上解析源、索引与状态库，并把 Rust 版本比较与 libapt 交叉校验
- 下载与升级健壮性：下载速度/剩余时间改为滑动窗口估算并按批写入磁盘；只要有文件最终下载失败就不再输出 `Fetched ...` 成功统计；`dot upgrade` 在刷新列表后无包可升时显示“所有软件包均为最新”而非 `Nothing to do.`；`dot fetch` 对镜像列表与 Release 探测带重试、健康检查与自动切换；缺失的 APT hook 程序（如 `/usr/bin/apt_hook_ubuntu_virt`）跳过并告警，不再以 127 中断事务
- 通过 `clap_complete` 提供包名与本地 `.deb` 路径的 Shell 补全
- 由 Rust CLI 自动生成 manpage
- 统一的终端输出格式：分步骤流程、圆角框、对齐表格、纯色块进度条与 emoji 视觉锚点；真实终端启用主题着色（标题、步骤、状态、表格、进度、错误与警告），终端能力不足时自动降级为 ASCII
- 启动问候：无参数运行 `dot` 显示斜向 3D 等距 Unicode “DOT” 字符画与版本号（`dot help` / `dot --help` 仍显示完整帮助，并以主题色 `dot Help` 标题开头）
- 兼容旧 Nala 配置与历史：静默回退读取 `/etc/nala/nala.conf`，静默一次性迁移 `/var/lib/nala/history`（debug 模式可查看诊断信息）
- 下载健壮性：聚合去重下载错误并给出换源/网络提示；镜像失效自动切换；`dot fetch` 选定镜像优先用于下载

## 命令

常见命令组：

```sh
dot update
dot upgrade
dot install ripgrep
dot install --only-upgrade ripgrep
dot remove ripgrep
dot autoremove
```

`install --only-upgrade` 会跳过未安装的请求包；升级所需的新依赖仍可被安装。

包信息查看：

```sh
dot list dot
dot search --names apt
dot show dot
dot show ./package.deb
dot policy dot
dot tree dot
dot backend
dot backend --machine
```

`show`（别名 `info`）读取指定归档的版本与元数据，并以键值框和依赖树呈现。文本大小遵循配置的单位（`Ui.unit = "Decimal"` 默认使用 `kB/MB/GB`；`"Binary"` 使用 `KiB/MiB/GiB`）。`list` 与 `search` 使用统一的包表格，`policy` 使用键值框、版本表与来源树。`--machine` 保留原始 Debian 控制字段与 JSON：`Installed-Size` 以 KiB 计、`Size` 以字节计，不含框线、颜色、emoji 或表头。

历史与别名：

```sh
dot history
dot history last
dot history undo last
dot history redo 12
dot history clear 12
dot history clear --all
dot --alias workstation install ripgrep
```

镜像选择：

```sh
dot fetch
dot fetch --auto
dot fetch --https-only --country US
```

大多数事务命令支持共享的安全与行为选项，例如 `--download-only`、`--simple`、`--update`、`--no-update`、`--assume-yes`、`--assume-no`、`--purge` 与 `--allow-unauthenticated`。`dot upgrade --print-uris` 以 JSON 输出计划下载的 URI，不打印步骤头，也不做任何更改。

交互式事务默认启用自动移除。在 `--assume-yes` 下，除非同时传入 `--autoremove`，否则 dot 会跳过隐式自动移除；显式的 `autoremove` 与 `autopurge` 命令不受影响。

直接 URL 安装可在末尾附带 SHA-256 或 SHA-512 摘要：

```sh
dot install 'https://example.org/package.deb:HEX_DIGEST'
```

## 后端架构（0.20.0 起点）

0.20.0 开始用 Rust 重写 APT 能力层，但**不要求工业级**：当前只落地了可独立验证的第一阶段，其余能力通过清晰接口与旧实现并存并可切换回退。下表列出当前能力边界。

| 能力 | 0.20.0 状态 |
| --- | --- |
| 源解析（`sources.list` / Deb822 `.sources`） | ✅ Rust 实现，已接入 `dot.sources` 首选镜像与 `dot fetch` 源去重，失败回退旧解析 |
| Debian 版本比较 | ✅ Rust 实现（dpkg 语义），`dot backend` 与 libapt 交叉校验 |
| `Packages` 索引解析（明文 / gz / xz / zst） | ✅ Rust 实现，`dot backend` 读取真实索引 |
| `Release` / `InRelease` 解析与 SHA-256 校验 | ✅ 解析与本地校验库已实现并测试；获取与签名验证仍由 libapt 负责 |
| dpkg 状态库读取 | ✅ Rust 只读解析，`dot backend` 使用 |
| 依赖求解 | 🧱 仅接口骨架（`src/backend/resolver.rs`），仍由 libapt `pkgDepCache` 求解 |
| 索引获取 / 签名校验 / 下载调度 | ❌ 仍由 libapt 与前端下载器负责 |
| 安装层 | ✅ 保留 dpkg（`src/backend/installer.rs` 定义边界） |

切换方式：`DOT_BACKEND=auto|rust|legacy`（优先）或配置 `[dot] backend = "auto" | "rust" | "legacy"`。默认 `auto` 在已重写的路径使用新后端，解析失败时记录 `debug!` 并回退旧路径；`legacy` 强制全部走旧实现。

## 配置

dot 读取 TOML 配置文件，当前结构见 [`dot.conf`](dot.conf)。当默认文件不存在时使用内置默认值；已存在但无法读取或内容无效的配置文件会报错，而不是被忽略。

顶层配置区域：

- `dot`：事务行为，例如自动移除、自动更新、完整升级、显示可升级包、simple 摘要、assume-yes 默认值、历史别名 `alias` 与后端选择 `backend`（`auto` / `rust` / `legacy`）
- `Ui`：输出模式、十进制或二进制单位格式以及 Emoji 显示宽度 `emoji_width`（`Auto` / `Narrow` / `Wide`）
- `Color`：颜色模式与包摘要、进度条、警告的主题配色

命令行标志会覆盖当前调用中的配置值。APT 选项可通过 `-o KEY=VALUE` 透传。dot 继承 APT 的 `APT::Install-Recommends` 与 `APT::Install-Suggests` 设置；显式的 recommends/suggests 选项优先于 APT 配置与 `-o` 覆盖。

`Color.theme.Regular` 与 `Color.theme.Highlight` 默认使用 `fg = "Reset"`，以跟随终端在浅色与深色主题下的前景色。`Highlight` 为粗体；`Regular` 使用 `modifier = ""`。两者都可以在 `dot.conf` 中通过命名颜色、256 色索引或十六进制颜色覆盖。

`Ui.mode` 默认为 `"Auto"`，在终端支持时使用增强的内联视图；`"Tui"` 启用可选的全屏界面，`"Plain"` 禁用增强终端界面。`--tui` 为当前调用选择 TUI 模式；`--no-tui` 将已配置的 TUI 模式恢复为自动内联行为。

Debian 包将 `/etc/dot/dot.conf` 作为 conffile 管理。升级时，dpkg 会自动替换未修改的打包文件，并在替换本地修改前提示。若保留了旧文件，可将其与 `/etc/dot/dot.conf.dpkg-dist` 比较；dot 会拒绝已废弃与未知字段。

旧版兼容：若 `/etc/dot/dot.conf` 不存在而旧的 `/etc/nala/nala.conf` 存在，dot 会静默回退读取旧配置（`--debug` 时输出一条提示），同时映射 `simple_summary`、`filesize_binary`、`scrolling_text` 并忽略 `transfer_speed_bits`。历史默认保存在 `/var/lib/dot/history`；当该目录不存在而旧的 `/var/lib/nala/history`（及其同级 `history.json`）存在时，dot 会一次性迁移旧历史，且已有 dot 历史目录始终优先；迁移会跳过 Nala 写入的 `"Nala"` 元数据键与无法解析的条目，旧文件原样保留。`--history-dir` 优先于 `DOT_HISTORY_DIR`；未设置 `DOT_HISTORY_DIR` 时仍兼容 `NALA_HISTORY_DIR`（`--debug` 时提示已弃用）。

## 构建与安装

系统依赖（Debian / Ubuntu）：

```sh
sudo apt-get install g++ libapt-pkg-dev pkgconf libssl-dev
```

需要 Rust 工具链（stable，支持 edition 2024；可通过 rustup 安装）。在仓库根目录构建并安装：

```sh
# release 构建
cargo build --locked --release
sudo install -Dm755 target/release/dot /usr/local/bin/dot

# 或使用 LTO 配置构建
cargo build --locked --profile=lto
sudo install -Dm755 target/lto/dot /usr/local/bin/dot
```

如需构建 Debian 安装包，安装 `just` 与 Debian 打包依赖后执行：

```sh
just deb
sudo apt install ./dist/debian/dot_*.deb
```

Debian 安装包会检测 `/usr/bin/dot` 冲突（例如系统已安装 Graphviz）。在交互式终端中安装时会列出 5 个处理选项：使用 `dot-apt`、使用 `dot-pkg`、自定义命令名、接管 `dot`（备份并在卸载时恢复现有 `/usr/bin/dot`），或撤回安装并卸载 dot 包；非交互环境默认使用 `dot-apt`。

## 开发

在构建依赖基础上，额外安装开发检查工具：

```sh
sudo apt-get install codespell
```

构建与测试：

```sh
cargo build --locked
cargo test --locked -- --test-threads 1
```

常用的 `just` 目标：

```sh
just build
just test
just clippy
just fmt
just check
```

`just check` 会运行拼写检查、Clippy、`cargo audit` 与 nightly `rustfmt`。可通过 `cargo install cargo-audit --locked` 或 `just setup-dev` 安装审计工具。CI 在构建软件包前审计已提交的 `Cargo.lock`；Ubuntu 构建使用该锁文件，Debian 构建从 Sid 解析 crate。

## 生成文件

Rust 构建脚本通过 `clap_mangen` 从 clap 解析器生成 manpage，使命令文档与驱动二进制的解析器保持一致。

## 安全说明

修改软件包的命令需要 root 权限。dot 会在执行系统修改前检查 root 权限，在提交前显示计划变更，将实际执行的事务记录到历史，并在系统标记需要重启时给出提示。

## 输出空格规范

人类可读输出遵循同一套空格规则，`tests/snapshots/format/render/spacing_conventions.txt` 为其快照门禁。

| 场景 | 规则 | 示例 |
| --- | --- | --- |
| emoji 与文字 | 中间一个空格 | `⬆️ Upgrade` |
| 状态徽章 | Unicode 括号内两侧各一空格；ASCII 不留 | `[ OK ]` / `[OK]` |
| 状态行 | 徽章后一个空格，正文与结尾 `,` 之间一个空格 | `[ OK ] 已写入源列表 ,` |
| 统计行 | 正文与结尾 `;` 之间一个空格 | `Fetched 1 MB in 1s (1 MB/s) ;` |
| 步骤头 | `emoji (1 / 6) : 标题`，括号内数字两侧、冒号两侧各一空格 | `🔄 (1 / 6) : Updating Package Lists` |
| 子步骤 | `[1/6] 标题`，方括号内不留空格 | `[1/6] Reading package lists` |
| 表格 | 每个单元格左右各一空格 | `│ Package │` |
| 方框 | 内容左右各一空格，与表格一致 | `│ ID: 7   │` |
| 键值 | 冒号后对齐到最宽标签 + 一个空格 | `Installed-Size: 1 kB` |
| 圆括号/方括号 | 紧贴内容，内侧不留空格 | `(q) quit`、`[2/3]` |
| 数值与单位 | 中间一个空格 | `2.1 MB` |
| 截断省略 | 省略号紧贴内容，不加空格 | `dot-pr...` |
| TUI 列 | 相邻列之间至少一空格 | `very-long-... 2/3` |
| 命令示例 | 反引号内原样保留，不加空格 | `dot list --upgradable` |

## 终端兼容性

- TTY + UTF-8：完整 Unicode 圆角框、emoji、表格、`====` 标题、主题着色与 `█`/`░` 纯色块进度条
- 非 TTY（管道/重定向）、`TERM=dumb`、非 UTF-8 locale：自动降级为 ASCII 安全字符，不输出光标控制或动态帧
- `NO_COLOR`（非空环境变量）、`--no-color`、`--color never`、`Color.mode = "Never"`：关闭颜色，保留布局
- `Ui.emoji_width = "Narrow"`（或 `DOT_EMOJI_WIDTH=1`）适配 Emoji 显示为 1 列的终端/字体；`"Wide"`（或 `DOT_EMOJI_WIDTH=2`）按 2 列计算
- 错误信息使用 Error 主题红色，警告使用 Warning/Notice 主题色；`NO_COLOR`、`--no-color` 或 `Color.mode = "Never"` 仍可关闭全部颜色
- `--machine` / JSON / `--print-uris`：不经过排版层，无 ANSI、emoji 或表头污染，适合脚本调用

## 许可证

本项目基于 Nala，遵循 [GPL-3.0-only](LICENSE)。

原 Nala 项目版权归其作者所有；dot 的修改部分同样以 GPL-3.0 发布。

## 致谢

- [Nala](https://gitlab.com/volian/nala) —— 本项目的上游基础
- 所有 Nala 贡献者与翻译者
