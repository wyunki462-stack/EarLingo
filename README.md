# 实时字幕翻译（Rust 版）

把电脑正在播放的声音（视频 / 会议 / 音乐里的语音）实时识别并翻译成中文字幕，悬浮显示在桌面上。
整个软件已用 **Rust** 重写，单文件 `RealtimeTranslator.exe` 约 **4 MB**，不再依赖 Python / PyTorch / Qt；界面、设置项、配置文件字段与旧版保持一致，并换上了新的耳朵声波图标。

## 快速使用

1. 双击 `RealtimeTranslator.exe`（或桌面快捷方式「实时字幕翻译」）。
2. 第一次启动会自动：
   - 启动本机 `whisper-server.exe`（CUDA）加载 `ggml-large-v3-turbo-q5_0.bin`（约 1 秒）；
   - 翻译引擎：
     - **原版（默认构建）**：自动启动本地 Basalt 并加载所选的 `.basalt` 大模型（约 15~25 秒）；
     - **GitHub 版（`github_edition` 构建）**：**不会随软件启动 Basalt**，控制条上提供「启动引擎」「停止引擎」按钮，点「启动引擎」再后台加载 Basalt，点「停止引擎」会立即停止并释放显存/内存。
3. 顶部出现紧凑的深色控制条：
   `● 实时字幕 正在监听系统声音 [暂停] [设置] [隐藏字幕] [启动引擎] [停止引擎] [收起] [透明模式] [退出]`
   - 播放视频 / 网课 / 会议时，字幕会自动出现在屏幕下方（默认宽度 1100、字号 28、不透明度 70%）。
   - **字幕窗自由缩放**：关闭「鼠标穿透」时，按住字幕窗可拖动位置；**拖动四条边或四角**可像 Windows 窗口一样自由改变大小/高度，松开后位置与尺寸自动保存到 `config.json`（`overlay_x`/`overlay_y`/`overlay_width`/`overlay_height`）。`overlay_height` 为 `0` 时表示自动高度，手动拖高/拖低后固定。
   - **透明模式**：控制条「收起」旁边的「透明模式」按钮，开启后字幕窗背景完全透明（使用纯黑 color key 抠透明，背景无黑点噪点）、文字默认纯黑；若设置了「字幕颜色」，透明模式下也按自定义色号显示（纯黑会映射为近黑，避免被色键抠掉）；再次点击切回深色半透明圆角面板；状态保存为 `overlay_transparent`。
   - **控制条拖动 / 收起**：按住控制条的空白、标题「实时字幕」或状态文字区域即可整条拖动，位置保存到 `bar_x`/`bar_y`。点「收起」后控制条原地缩成精简条，只保留 `● 实时字幕 正在监听系统声音 [展开]`，点右侧「展开」即可拉回完整控制条；收起状态保存为 `bar_collapsed`。**左键单击托盘图标**也可切换收起/展开；**右键单击托盘图标**弹出菜单（显示控制条与字幕 / 暂停继续 / 设置 / 退出）。
4. 点击「退出」、右键右下角耳朵托盘图标 →「退出」、或关闭任务栏窗口，都会停止声音捕获，并**一起关闭由本软件启动的 Basalt 和 whisper-server**，释放显存/内存。若复用外部已运行的 Basalt（内存充足时），则不会关闭它；GitHub 版手动「启动引擎」启动的 Basalt 会随退出一起关闭。

> 控制条找不到时：左键单击右下角托盘里的耳朵图标，或右键托盘图标 →「显示控制条与字幕」，或再次双击桌面快捷方式。同一程序目录只允许运行一个实例。

## 功能

- **系统声音捕获**：WASAPI Loopback，捕获默认播放设备或设置中指定的播放设备（无需声卡回环线）。
- **流式字幕**：VAD 按停顿自动分句，说话中每约 1.2 秒给出中间译文快照，停顿约 0.5 秒后定稿，不会等整段长句说完才显示。内置启动底噪校准、抗背景音乐 VAD 阈值、Whisper 低置信/复读幻觉过滤与重复片段去重，避免连续背景音乐造成只重复单字“卡住”。
- **音源语言自动检测**：默认 `auto`，Whisper 每句自动判断语言（日语、英语等）；也可在设置中固定为日语 / 英语 / 中文 / 韩语等。
- **译文语言自选**：默认「跟随系统设置」（读取 Windows 显示语言，中文系统 → 简体中文），可选简中 / 繁中 / English / 日本語 / 한국어 / Español / Français / Deutsch / Русский / Português / Tiếng Việt / ไทย / Bahasa Indonesia / العربية。
- **翻译引擎三选一**：
  1. **本地 Basalt 大模型**（默认）：自动发现 `D:\ComputerTools\LocalAI\basalt` 并加载所选 `.basalt` 模型；原版自动启动，GitHub 版需点控制条「启动引擎」手动启动/停止；退出或切换引擎时自动关闭。外部已运行且可用内存 ≥ 4.4 GB 时直接复用。
  2. **云端 API（OpenAI 兼容）**：DeepSeek / OpenAI / 阿里云百炼（通义千问）/ 硅基流动 / 智谱 GLM / Kimi / OpenRouter / 自定义；支持填写 API 地址、Key、模型，`获取模型列表`、`测试连接`。
  3. **本地 OpenAI 兼容服务**：Ollama / LM Studio / vLLM / llama.cpp server / 自定义；支持获取模型列表与测试连接。
- **设置页**：所有旧版选项保持不变（语言、引擎、Basalt 模型、云端/本地服务、字幕显示参数、本地模型与数据说明、恢复默认、取消、保存并应用）；字幕显示中新增「字幕颜色」色号输入（`#RRGGBB` / `#RGB`）与快捷色点（白/明黄/金/青/绿/粉），可一键恢复默认；固定底栏 + 中间区域滚轮滚动，深色下拉列表。
- **其他**：置顶无边框圆角字幕窗、原文/译文双行显示、字幕停留时间（0=常驻）、鼠标穿透、透明黑字模式、字幕窗拖边缩放、字幕颜色色号、控制条整条可拖动并支持原地收起/展开精简条、托盘左键切换/右键菜单、单实例保护、日志 `logs/app.log`、配置 `config.json`。

## 设置项与配置

配置文件位于 exe 同目录的 `config.json`，字段与旧版完全兼容（旧版 `translator_model` 等未知字段会原样保留）：

`source_language`、`target_language`、`translation_backend`（`basalt` / `cloud` / `local_api`）、`asr_model`、`device_mode`、`model_dir`、`audio_device_index`、`vad_aggressiveness`、`basalt_dir`、`basalt_model`、`basalt_port`、`cloud_preset`、`cloud_base_url`、`cloud_api_key`、`cloud_model`、`local_preset`、`local_base_url`、`local_model`、`show_original`、`font_size`、`opacity`、`click_through`、`hide_delay`、`overlay_width`、`overlay_height`（0=自动高度）、`overlay_transparent`（透明模式）、`subtitle_color`（字幕色号，留空=默认普通模式白/透明模式黑，或 `#RRGGBB`）、`overlay_x`、`overlay_y`、`bar_x`、`bar_y`、`bar_collapsed`（控制条是否收起为精简条）。

- API Key 可留空，程序会按服务商读取环境变量（如 `DEEPSEEK_API_KEY` / `OPENAI_API_KEY` 等）以及 `RT_API_KEY`；填写后会保存在本机 `config.json`（已加入 `.gitignore`，不会提交到 git）。
- 设置「保存并应用」：切换语言/引擎/模型/Basalt 参数时会自动重启翻译与识别流水线；仅改字号、透明度、宽度、停留时间等立即生效，无需重启。

## 语音识别（whisper.cpp CUDA）

Rust 版不再使用 faster-whisper / PyTorch，改用 whisper.cpp 官方预编译 CUDA 版 + `ggml-large-v3-turbo-q5_0.bin`（约 547 MB）：

- 可执行目录：`D:\ComputerTools\LocalAI\RealtimeTranslator\asr\whisper-cpp\Release\`（包含 `whisper-server.exe`、`ggml-cuda.dll`、`cublas64_12.dll` 等）
- 模型文件：`D:\ComputerTools\LocalAI\RealtimeTranslator\asr\whisper-cpp\models\ggml-large-v3-turbo-q5_0.bin`
- 可用环境变量 `RT_WHISPER_DIR`、`RT_WHISPER_MODEL` 覆盖以上路径。
- 程序会自动选择一个空闲本地端口启动 `whisper-server.exe`（`-l auto -nt -t 8 -nc`，其中 `-nc` 禁止 whisper.cpp 服务端跨请求保留上一次解码上下文，避免流式前缀快照互相污染导致只出尾巴/复读单字），预热后每次识别约 0.2~0.6 秒；退出时结束进程。日志写入 `logs\whisper_server.log`。

## 从源码构建

源码就在本目录（`Cargo.toml` / `build.rs` / `src/` / `assets/`）。源码同时支持两种构建：

```powershell
# 原版：软件启动时自动加载本地 Basalt（旧行为）
cargo build --release
# GitHub 版：不随软件启动本地 Basalt，控制条点「启动引擎」手动启动，可「停止引擎」
cargo build --release --features github_edition
# 产物：target\release\RealtimeTranslator.exe（约 4 MB，已嵌入耳朵图标、无控制台窗口）
cargo test          # 运行 VAD 分句单元测试
```

环境要求：Windows x64，Rust 工具链（`stable-x86_64-pc-windows-gnu` 或 `msvc` 均可）+ MinGW `windres`（用于把 `assets/app.ico` 编进 exe；若用 MSVC 工具链，请把 `build.rs` 里的 `-mwindows` 改为 `/SUBSYSTEM:WINDOWS` 并确保有 `rc.exe`/`windres` 可编译资源）。

> 本机提示：系统用户目录含中文，MinGW `ld` 无法打开中文路径下的 Rust sysroot / cargo 缓存，因此构建或跑测试时可把 GNU 工具链与 cargo 缓存放到纯英文路径（例如 `D:\Rust\gnu`、`D:\Rust\cargo-home`），设置 `CARGO_HOME=D:\Rust\cargo-home`、把 `D:\Rust\gnu\bin` 加入 PATH 后调用 `D:\Rust\gnu\bin\cargo.exe build --release`（GitHub 版加 `--features github_edition`）。

## 目录结构

```
RealtimeTranslator.exe    主程序（约 4 MB，无控制台）
config.json               本机配置（用户设置，含 API Key 时请勿公开）
config.example.json       默认配置示例
assets/app.ico            多尺寸图标（耳朵 + 声波 + 字幕线）
src/
  main.rs                 单实例、Windows GUI 入口
  config.rs               配置、语言/预设表、Basalt 模型扫描、日志
  text_utils.rs           翻译提示词、译文清理、目标语言判断
  vad.rs                  VAD 流式分句（20ms 块 / 1.2s partial / 300ms 静音 final）
  whisper.rs              whisper.cpp CUDA 服务启动、调用、清理
  audio.rs                WASAPI Loopback 系统声音捕获 → 16 kHz mono
  translator.rs           Basalt 自动启停 / 云端 API / 本地兼容服务
  pipeline.rs             识别→翻译流水线线程与事件
  ui.rs                   eframe/egui 界面（控制条、设置页、置顶字幕窗、托盘、透明模式、缩放）
logs/app.log              运行日志
```

## 测试记录（本机验证）

- `cargo test` VAD 两项测试通过。
- 实测环境：RTX 5070 Ti 16GB / 32GB DDR5 / Windows 11。
- Basalt 加载约 10~15 秒，预热后短句翻译约 0.1~0.8 秒；whisper.cpp CUDA 单次识别约 0.5 秒，自动语言检测正确（en / ja）。
- 播放英文测试语音：流式部分译文与最终译文均正常显示（如 “Hello everyone -> 大家好”、“Today is a beautiful day -> 今天天气真好”）。
- GitHub 版实测启动时不启动 `basalt.exe`；点「启动引擎」后日志出现 `翻译引擎已启动` 并出现 Basalt 进程；「停止引擎」关闭 Basalt 并释放显存。
- 控制条：按住空白/标题/状态文字可拖动并保存位置（实测窗口从 (63,63) 拖到 (192,155)，`bar_x/bar_y` 更新为 109,88）；点「收起」缩为 254 逻辑像素紧凑精简条（不留空白）（只显示「● 实时字幕 正在监听系统声音」+「展开」按钮），点「展开」恢复 860 逻辑像素完整条（「收起」按钮位于「暂停」左边）；状态持久化到 `bar_collapsed`。托盘左键同样切换收起/展开；再次启动 exe 写入 `.show_bar` 会自动展开并恢复控制条。
- 字幕窗：拖动右边缘 220 物理像素后 `config.json` 从 1100×自动高度变为 1226×115 并记录 `字幕窗大小已保存：1226×115，位置 (541, 1049)`；重启后保持该尺寸。拖动采用 Win32 物理鼠标按键状态，光标移出窗口边界仍可连续缩放。
- 透明模式：控制条「透明模式」切换后 `overlay_transparent` 持久化；开启时背景 ColorKey 抠透明、文字纯黑，截图确认背景可见下层网页/视频；关闭后恢复深色圆角面板。
- 点击「退出」后确认 `RealtimeTranslator.exe`、`basalt.exe`、`whisper-server.exe` 全部退出，基座端口释放，日志记录 `Basalt 翻译服务已关闭` / `whisper-server 已关闭`。
- 旧 Python 运行时（`.venv`、`rt_translator`、VBS/BAT 启动脚本等）与不再使用的 faster-whisper 模型已清理。




