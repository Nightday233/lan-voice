# LAN Voice · 局域网语音通话（PC 互通版）

[![License: MIT](https://img.shields.io/badge/license-MIT-2dd4bf.svg)](LICENSE)
[![Latest release](https://img.shields.io/github/v/release/Nightday233/lan-voice)](https://github.com/Nightday233/lan-voice/releases)
[![Platform](https://img.shields.io/badge/platform-Windows%20x64-0a1815.svg)](#)
[![Rust](https://img.shields.io/badge/rust-1.8x-orange.svg)](#)

按《Rust 跨端语音通话：四端构建手册》的架构先落地的 **PC（Windows）互通** 版本：
同一份 Rust 语音核心 `callcore`，加一个 Slint + cpal 的桌面壳，两台（或多台）同一局域网内的电脑
可以直接点对点语音通话，**不需要服务器、不需要账号**。Android / iOS 壳按手册后续章节再接入。

![LAN Voice](brand/lanvoice-banner.png)

![空闲界面](docs/screenshots/01-idle.png)

| 来电提醒 | 通话中（安全码核对） |
| --- | --- |
| ![来电](docs/screenshots/03-incoming.png) | ![通话中](docs/screenshots/04-incall.png) |

---

## 1. 已实现的功能

- **直连呼叫**：输入对方界面显示的 `IP:端口` 即可呼叫；默认端口 `9000`。
- **局域网发现**：点「查找局域网好友」发送 UDP 广播探测，附近运行本软件的电脑会自动回应，点列表即可呼叫。
- **完整呼叫状态机**：空闲 → 呼叫中 → 对方振铃 → 通话中；支持接听、拒绝、取消、挂断、忙线提示、35 秒无人接听自动结束。
- **语音链路**：48 kHz 单声道、20 ms 帧、Opus（VoIP 模式，32 kbps VBR + 带内 FEC）、抖动缓冲（目标 3 帧 = 60 ms）与丢包隐藏（Opus PLC）。
- **端到端加密**：每次通话临时生成 X25519 密钥对，HKDF-SHA256 派生会话密钥，ChaCha20-Poly1305 加密每个 Opus 帧，序号作 nonce + 64 包滑动防重放窗口；两端显示同一 6 位**安全码**，口头核对一致即可确认无中间人。
- **实时交互**：静音开关、麦克风/扬声器电平条、通话计时、收发帧数 / 缓冲延迟 / 丢包统计、事件日志。
- **音频设备与热插拔**：默认跟随系统输入/输出设备（无默认时回退到第一个可用设备），也可用 `--input` / `--output` 按名称子串指定。采集与播放各有一个守护线程：启动时没有麦克风、甚至接通电话后才插入麦克风/耳机，都会自动识别并接入，无需重启，界面状态行与事件日志同步更新；设备被拔掉时约 3 秒内提示「已断开 · 正在重连…」并持续重试。
## 2. 快速开始

### 2.1 直接用打包好的程序

解压 `dist/LANVoice-0.1.0-win64.zip` 后双击 `lanvoice.exe`。

- 首次启动 Windows 防火墙会询问是否允许网络访问，请勾选**专用网络**并点「允许访问」（局域网互通必需）。
- 左侧「本机信息」里的地址（如 `192.168.1.23:9000`）就是给对方填的地址。
- 两台电脑连同一个 Wi-Fi / 交换机后，在任意一台输入对方地址点「呼叫」；或在左侧点「查找局域网好友」后直接点对方条目。
- 对方界面弹出「来电提醒」，点「接听」即建立通话；通话中双方安全码应完全一致。

> 没有第二台电脑时可在**同一台机器**开两个实例自测：
> 先启动 `lanvoice.exe`（占用 9000），再启动 `lanvoice.exe --port 9001 --name 测试B`，
> 然后在第一个窗口呼叫 `127.0.0.1:9001`。

### 2.2 从源码构建（Windows 10/11 x64）

前置条件（对应手册第六章）：

1. 已安装 Rust 稳定版工具链，默认目标为 `x86_64-pc-windows-msvc`（<https://rustup.rs>）。
2. 已安装 Visual Studio Build Tools，勾选「使用 C++ 的桌面开发」（提供 MSVC 链接器、Windows SDK 与 CMake；`libopus` 的构建脚本需要 CMake）。
3. 有 Git Bash（或任意 bash）用于执行脚本。

```bash
cd pc-voice-chat
bash scripts/build-windows.sh        # 测试 → 编译 core → 编译桌面壳 → dist/windows/lanvoice.exe
bash scripts/package-windows.sh      # 可选：再打成 dist/LANVoice-0.1.0-win64.zip（需要 python）
```

也可以直接手敲 cargo 命令：

```bash
cargo test -p callcore

cargo build --release -p callcore --target x86_64-pc-windows-msvc
cargo build --release -p desktop
# 产物：target/release/lanvoice.exe
```

> 仓库自带 `.cargo/config.toml`，把 crates.io 换成阿里云稀疏镜像以加速国内下载；不需要可删除该文件（`Cargo.lock` 已锁定版本）。
> 首次构建需要从源码编译 `libopus`（`opusic-sys` 通过 CMake 构建），之后增量构建很快。

### 2.3 命令行参数

| 参数 | 说明 |
| --- | --- |
| `--port <端口>` / `-p` | 监听 UDP 端口，默认 `9000`。同机跑第二个实例时改为 `9001` 等 |
| `--name <名称>` | 对方来电/通话界面显示的本机名称，默认取计算机名 |
| `--input <子串>` | 指定麦克风设备名（包含该子串即可，不区分大小写） |
| `--output <子串>` | 指定扬声器设备名（包含该子串即可，不区分大小写） |
| `--dial <IP:端口>` | 启动约 1 秒后自动呼叫指定地址（脚本联调/自测用） |

## 3. 工程结构（与手册的对应关系）

```text
pc-voice-chat/
├── Cargo.toml                # workspace: core + desktop
├── .cargo/config.toml        # crates.io 镜像（可删）
├── core/                     # callcore：平台无关的语音核心（手册第 2 章）
│   ├── Cargo.toml            # crate-type = ["rlib", "cdylib", "staticlib"]
│   ├── src/
│   │   ├── lib.rs            # 对外导出
│   │   ├── protocol.rs       # 26 字节 UDP 包头、INVITE/RINGING/ACCEPT/REJECT/BYE/AUDIO/发现报文
│   │   ├── crypto.rs         # X25519 + HKDF-SHA256 握手、ChaCha20-Poly1305、防重放窗口
│   │   ├── codec.rs          # Opus 48 kHz 单声道 20 ms 封装
│   │   ├── jitter.rs         # 抖动缓冲 + 丢包隐藏（PLC）调度
│   │   └── engine.rs         # UDP 线程、呼叫状态机、发现、PCM 输入/输出接口
│   └── tests/loopback.rs     # 双引擎走真实回环 UDP 的端到端测试
├── desktop/                  # 桌面壳（手册第 6 章）
│   ├── Cargo.toml
│   ├── build.rs              # 编译 Slint 界面；调用 Windows SDK rc.exe 嵌入 exe 图标与版本信息
│   ├── assets/               # 窗口图标 app-icon.png 与 exe 图标 lanvoice.ico
│   ├── ui/app.slint          # Slint 界面
│   └── src/
│       ├── main.rs           # 事件循环、状态/日志、Slint ↔ Engine 胶水、音频热插拔状态
│       └── audio.rs          # cpal WASAPI 守护线程：重试建流、心跳看门狗、线性重采样、960 样本分帧
├── brand/                    # Logo 与图标（SVG 母版 + 各尺寸 PNG + ICO + 横幅）
├── scripts/
│   ├── build-windows.sh      # 一键测试 + 构建 Windows 版
│   ├── package-windows.sh    # 构建并打 zip
│   └── make_brand.py         # 由同一套几何参数重新生成 brand/ 与 desktop/assets/ 图标
└── docs/screenshots/         # 界面截图
```

和手册条款的对应：

- **第 2 章 core 边界**：`core` 不依赖任何音频设备或 GUI crate，只接收/返回 960 样本的 PCM 帧与事件，因此可在四端编出完全一致的逻辑；`crate-type` 已同时声明 `rlib`（桌面壳直接链接）、`staticlib`（将来 iOS/macOS 封 XCFramework）、`cdylib`（将来 Android 的 `.so`）。
- **第 2 章 UniFFI**：PC 壳与 core 同为 Rust，直接以 `rlib` 链接 `CallEngine` 等价接口（`callcore::Engine`）即可，无需经 FFI。等做 Android/iOS 时再按手册在 `core` 上加 `uniffi` 导出与 `uniffi-bindgen` 生成 Kotlin/Swift 绑定，不影响当前协议与引擎。
- **第 6 章 Windows**：MSVC 原生编译；Rust 侧音频后端用 `cpal` 调 WASAPI；桌面壳用 Slint 纯 Rust 编写，`cargo build --release -p desktop` 直接产出 `lanvoice.exe`。手册中 Tauri 打包（NSIS/MSI）与代码签名的步骤暂未接入，后续要分发安装包时可在本工程外加一层壳或迁到 Tauri。
- **macOS / Linux**：`core` 与 `desktop` 没有 Windows 专属代码（Slint 的软件渲染后端、cpal 的 CoreAudio/ALSA 都跨平台），理论上在 macOS 执行 `cargo build --release -p desktop` 即可得到 `.app` 可执行文件；但本机是 Windows，**未实际编译验证过 macOS 产物**，签名/公证按手册第五章后续处理。

## 4. 协议与安全设计速览

| 项目 | 取值 |
| --- | --- |
| 传输 | UDP 单端口（默认 9000），所有报文共用一个 socket |
| 包头 | `magic "VCAL"(4) + version(1) + kind(1) + flags(2) + call_id(8) + seq(4) + timestamp(4) + payload_len(2)`，共 26 字节（大端） |
| 呼叫建立 | `INVITE`（呼叫方临时公钥 A、随机数 Na、昵称）→ `RINGING`（被叫临时公钥 B、随机数 Nb、密钥确认 tag、昵称）→ `ACCEPT`（确认 tag）→ 通话；`REJECT` 带原因（忙线/拒接/超时/不支持），`BYE` 挂断/取消 |
| 密钥派生 | `X25519(A,B)` 共享密钥 + HKDF-SHA256（salt = `call_id || Na || Nb`，info = `callcore/v1/audio`）→ 32 字节会话密钥 |
| 密钥确认 | `RINGING` 与 `ACCEPT` 携带 `SHA256(key || label)` 前 8 字节，双方校验通过才进入通话 |
| 安全码 | `SHA256(key || "sas")` 取 4 字节取模 1,000,000，显示为 6 位数字（如 `341 637`），两端一致即说明密钥一致 |
| 媒体加密 | 每帧 ChaCha20-Poly1305；nonce = `0x00000000 || seq(u64)`；AAD = 26 字节包头；序号单调递增，64 位滑动窗口拒收重放/过期包 |
| 语音编码 | Opus 48 kHz 单声道 20 ms（960 样本），32 kbps VBR，复杂度 5，开启带内 FEC 与 5% 抗丢包估计 |
| 抖动缓冲 | 目标 3 帧（60 ms）深度或 60 ms 等待后起播；乱序按序号重排；缺包用 Opus PLC 连续隐藏最多 5 帧（100 ms）后转为静音并快速恢复；序号跳跃 > 50 视为新流重同步 |
| 超时 | 呼叫/振铃 35 秒无应答自动结束；呼叫方每 400 ms 重发 `INVITE`（最多 5 次），被叫每 500 ms 重发 `RINGING`；`ACCEPT` 丢失时被叫收到首帧可解密音频会自动补进通话 |
| 局域网发现 | `Discover` 广播到 `255.255.255.255:9000` 与 `127.0.0.1:9000`；在线实例以 `Announce`（昵称、端口、忙闲）单播回应；前端每 6 秒过期条目 |

安全边界说明：握手报文本身不加密，安全性来自 X25519 会话密钥 + 6 位安全码的口头核对（类似 Signal 的安全码模型）；若不做安全码核对，理论上存在局域网中间人风险。仅设计用于可信局域网，未实现 NAT 穿透、中继、群呼、录音或视频。

## 5. 测试与验证

- `cargo test -p callcore`：**24 个测试全部通过**（纯逻辑单元测试 18 个 + 回环集成测试 6 个）。
  - 协议编解码与非法包拒绝、昵称 UTF-8 截断；
  - 握手：两端派生相同密钥/tag/安全码、不同 `call_id` 派生不同密钥、加解密往返、篡改密文/AAD/序号/截断 tag 均失败、重放窗口边界；
  - Opus：440 Hz 正弦编解码能量保持（偏差 < 15%，平均包长 < 160 字节）、PLC 输出非静音；
  - 抖动缓冲：预缓冲、乱序重排、丢包隐藏、重复/迟到丢弃、连续 5 次 PLC 后饥饿与快速恢复、大跳变重同步；
  - 双引擎真实 UDP 回环：完整呼叫 + 双向音频（解码 RMS 校验）+ 静音不发包 + 挂断、拒接/忙线、取消/无人接听超时、无监听对端超时后引擎仍健康、发现协议、伪造音频包被丢弃且不影响通话。
- `cargo test -p desktop`：**3 个测试通过**——设备名裁剪、音频状态分类（检测中 / 可用 / 不可用·断开）、状态迁移日志（不可用→可用提示「已接入并启用」，可用→断开提示「接入后将自动恢复」，重复失败不刷屏）。
- 桌面端实测（Windows 11，本机双实例 9000 ↔ 9001）：界面完成 呼叫 → 对方振铃 → 来电提醒 → 点击接听 → 通话中（两端安全码一致）→ 静音切换 → 挂断 → 回到空闲，日志逐条正确。
- **真实音频设备实测**（2026-12-27，测试机接有 USB 耳机）：状态行显示「麦克风：耳机 (REDMI 头戴降噪耳机)」「扬声器：MAG274Q QD E2 (NVIDIA H…」；接听后两端统计各自 `已发送 / 已接收 ≈ 222 帧` 并同步增长，安全码 `113 560` 一致，说明 **cpal 采集 → 重采样 → Opus → 加密 → UDP → 解密 → Opus → 重采样 → cpal 播放** 整条真实链路可用。
- **音频热插拔**：用 `--input "不存在的麦克风"` 启动模拟「没有麦克风」，界面显示「麦克风不可用：未找到「…」 · 重试中」，日志提示「音频设备未完全就绪，可先接听，接入后会自动恢复」，其余功能不受影响；守护线程每 1.2 秒重新枚举设备，一旦出现即建流并切回「麦克风：…」。设备被拔掉时心跳看门狗在约 3 秒后判定断开并重建。受测试机权限限制（非管理员，无法禁用/启用 PnP 音频端点），**物理拔插的现场演示未做**；断连/恢复的状态机与日志由上述单测覆盖。
- 图标验证：标题栏窗口图标（`Window.icon`）、exe 资源图标与版本信息（`rc.exe` 编译 `lanvoice.ico` 后链接）均已嵌入并显示正常。

## 6. 已知限制与后续路线

当前限制：

- 仅 IPv4、仅局域网直连（跨 NAT/公网需中继或打洞，不在本版范围）。
- 单声道语音，无回声消除（AEC）。同一房间两端外放且音量较大时可能啸叫，建议戴耳机。
- 输入/输出跟随系统默认设备或启动参数 `--input` / `--output` 指定；设备插拔会自动重连，但界面暂不提供设备下拉切换（换设备请在系统里改默认设备，或重启时带参数）。
- 设备断开检测依赖回调心跳（3 秒无回调判定断开），所以拔掉设备后界面约 3～4 秒才更新状态；期间该方向无声。
- 局域网发现固定向 **9000** 端口发探测（`Announce` 会带回对端实际端口）；改了端口的实例请用 `IP:端口` 手动呼叫。
- 通话中尚无心跳超时：若对方直接结束进程或断网，本端不会立刻自动挂断（需要手动点「挂断」；正常点挂断/关窗口会发送 `BYE` 通知对端）。
- Windows 音频走 WASAPI 共享模式默认设备格式，重采样为线性插值（语音够用，非高保真音乐级）。
- 只做了 Windows 可执行文件，未打包 MSI/NSIS 安装程序、未做代码签名。

按手册继续推进的建议顺序：

1. **Android**（手册第三章）：给 `core` 加 UniFFI 导出 → `cargo ndk` 出三 ABI `.so` → Kotlin 绑定 + JNA `@aar` + `microphone` 前台服务 + Oboe 采集，协议与本工程完全兼容，可与 PC 互通。
2. **iOS / macOS**（手册第四、五章）：`core` 编 `staticlib` → XCFramework → Swift 绑定 + SwiftUI 壳 + 麦克风权限/后台模式/entitlements 与公证。
3. **Windows 分发**：在 `desktop` 外接 Tauri 打包 NSIS/MSI，或补 `signtool` 签名；`.github/workflows/build.yml` 复用 `scripts/build-windows.sh`。

## 7. 常见问题排查

| 现象 | 处理 |
| --- | --- |
| 启动显示「无法启动 LAN Voice · 无法绑定 UDP 端口 9000」 | 9000 被占用（可能已开着一个实例）。关掉旧实例，或 `--port 9001` 换端口 |
| 对方收不到来电 | 确认两台电脑在同一网段；确认 Windows 防火墙已允许 `lanvoice.exe` 的专用网络访问；确认填的地址是对方左侧显示的完整 `IP:端口`；可先点「查找局域网好友」看能否发现 |
| 「查找局域网好友」搜不到 | Windows 防火墙拦截了广播/入站 UDP；或路由器开启了 AP 隔离；直接用 `IP:端口` 手动呼叫即可 |
| 左侧显示「麦克风不可用 / 扬声器不可用」 | 正常现象：软件会每 1.2 秒自动重试，插好麦克风/耳机（或在系统声音里设为默认）后无需重启，状态行会自动变成「麦克风：设备名」。若一直不可用，检查系统是否禁用/静音了该设备；用了 `--input` / `--output` 时确认名称子串拼写正确 |
| 启动时没麦克风，接通后才插上 | 会自动接入并开始发送语音，日志出现「麦克风已接入并启用：…」；若对方仍听不到，看通话统计里的「已发送」帧数是否开始增长 |
| 能接通但双方听不到声音 | 看通话界面的电平条与统计行：发送帧数不增长说明麦克风没采到声音（检查系统静音/权限，或 `--input` 换设备）；对方发来的帧数在涨而无声检查扬声器与音量 |
| 通话卡顿/断续 | 抖动缓冲与丢包统计会显示丢包数；尽量用 5 GHz Wi-Fi 或网线，关闭系统节能代理；当前抖动目标 60 ms 对局域网足够 |
| 自己听到回声/啸叫 | 同房间外放导致，戴耳机或把两端拉开 |
| 构建报 `cmake` 未找到 | 安装 VS Build Tools 的「使用 C++ 的桌面开发」工作负载；`scripts/build-windows.sh` 会自动在 Visual Studio 目录里找 `cmake.exe` |
| 构建报链接错误 `link.exe not found` | 同上，缺 MSVC 工具链（对应手册第八章 Windows 行） |

## 8. 品牌与图标（Logo）

![LAN Voice Logo](brand/lanvoice-logo-horizontal-tagline.png)

- **设计**：深墨绿圆角方形底（与软件界面同色系 `#0a1815` / `#2dd4bf`），中间 5 根圆头声波柱——中间最高、向两侧递减，外两柱半透明，带薄荷青纵向渐变与顶部柔光；中间一柱最亮，读作「说话的声音」，也和界面里的电平条呼应。简洁几何、无文字，16 px 小尺寸下仍可辨认（≤24 px 自动切换为 3 柱简化版）。
- **字标**：「LAN」用近白 `#f2fbf8`，「Voice」用主色青 `#2dd4bf`，Segoe UI Semibold；副标「局域网语音通话 · 端到端加密」用淡青灰 `#6d9a91`。
- **文件**（`brand/`）：

  | 文件 | 用途 |
  | --- | --- |
  | `lanvoice-icon.svg` | 图标矢量母版（1024，可无损缩放） |
  | `lanvoice-icon-{1024,512,256,128,64,48,32,24,16}.png` | 各尺寸透明 PNG（24/16 为 3 柱简化版） |
  | `lanvoice.ico` | 多尺寸 Windows 图标（256/128/64/48/32/24/16），已嵌入 exe 与窗口标题栏 |
  | `lanvoice-logo-horizontal-{dark,light}.png`、`lanvoice-logo-horizontal-tagline.png` | 横排组合标：深色底 / 浅色底 / 带副标 |
  | `lanvoice-logo-stacked-{dark,light}.png` | 竖排组合标（头像、启动页、文档封面） |
  | `lanvoice-banner.png` | 1600×460 项目横幅（README、发布页） |
  | `lanvoice-brand-sheet.png` | 一页式品牌总览（深浅底、组合标、多尺寸对照） |

- **重新生成**：`python scripts/make_brand.py`（需要 Pillow；改配色或柱形参数即可整体换肤，脚本同时更新 `desktop/assets/app-icon.png` 与 `desktop/assets/lanvoice.ico`）。修改图标后重新 `cargo build --release -p desktop` 即可嵌入 exe。

## 9. 版本与许可

- **许可**：[MIT](LICENSE) © 2026 Nightday233 —— 可自由使用、修改、再发布（保留版权与许可声明即可）。
- **参考手册**：本项目按《Rust 跨端语音通话：iOS / Android / macOS / PC 构建手册》的架构先实现 PC 互通版；Android / iOS 壳与 macOS 版可按同一份 `core` 继续接入。
- 版本：v0.1.0 · 2026-12-27（图标 + 音频热插拔）
- 主要依赖：`opus 0.4`（libopus）、`chacha20poly1305 0.10`、`x25519-dalek 2`、`hkdf 0.12`、`sha2 0.10`、`cpal 0.15`、`slint 1.19`、`local-ip-address 0.6`；版本由 `Cargo.lock` 锁定。
