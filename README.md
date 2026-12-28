# Relay for OpenCode

> OpenCode V2 的模型策略台：把「用哪个模型、按什么顺序、为什么」变成一份可解释、可回滚的配置。

当前阶段：**M2–M5 主干完成**（目录/评分、策略/写回、导出/网关、设置/托盘）。
待完成：签名、公证、自动更新、cc-switch 导入。
技术选型：Tauri 2 + Rust + React/TypeScript。

## 文档

| 文档 | 内容 |
|---|---|
| [01 需求分析](docs/01-需要分析.md) | 范围、功能需求、评分公式、写回规范、数据模型、里程碑 |
| [02 同类软件调研](docs/02-同类软件调研.md) | cc-switch / opencode-config-tool / LiteLLM / Switchyard 对比与自研结论 |
| [03 评分数据源与题库](docs/03-评分数据源与题库.md) | models.dev / LMArena / SWE-bench / Terminal-Bench / BFCL 接入与评分流水线 |
| [04 系统设置与品牌](docs/04-系统设置与品牌.md) | 设置项清单、托盘/自启/启动隐藏、Logo 与打包资产 |
| [05 决策记录](docs/05-决策记录.md) | ADR：网关范围、命名、Logo、共存、评分预设 |
| [06 实现说明](docs/06-实现说明.md) | M0 目录结构、命令契约、安全约束、已知限制 |
| [07 M1 实现说明](docs/07-M1-实现说明.md) | 钥匙串、凭证解析、厂商预设、连通性探测、Schema 校验 |
| [08 M2–M5 实现说明](docs/08-M2-M5-实现说明.md) | 模型目录/评分、策略/写回、导出/网关、设置/托盘 |
| [09 架构升级与任务拆解](docs/09-架构升级与任务拆解.md) | 从零安装引导、数据归属、V1/V2 统一、代理链、i18n、任务表 |
| [11 模型生命周期与自动发现](docs/11-模型生命周期与自动发现.md) | 状态机、网关降级、扫描调度、候选池、通知与设置 |
| [12 配置真源与按钮职责](docs/12-配置真源与按钮职责.md) | 模型状态以配置文件为唯一真源、按钮职责合并与审计约束 |

## 快速开始

```bash
bun install
bun run tauri dev      # 桌面应用
bun run dev            # 仅浏览器 + mock 数据
bun run build          # tsc + vite build
cargo test -p relay-core
```

## 安装包

每个版本的 GitHub / Gitee Release 同时提供以下安装包，另附 `SHA256SUMS.txt`：

| 平台 | 架构 | 安装包 |
|---|---|---|
| macOS | Apple Silicon / Intel | `Relay_<版本>_aarch64.dmg`、`Relay_<版本>_x64.dmg` |
| Windows | x64 | `Relay_<版本>_x64-setup.exe`、`Relay_<版本>_x64_en-US.msi` |
| Linux | x64 | `Relay_<版本>_amd64.deb`、`Relay_<版本>_amd64.AppImage` |

多平台构建由 `.github/workflows/build-installers.yml` 在对应原生 runner 上完成；推送 `v*` tag 后自动构建并发布到 GitHub，Gitee 附件由本机执行 `scripts/mirror_gitee_release.py --tag v<版本>` 从 GitHub 回读校验后同步上传（避开 GitHub runner 到 Gitee 的写超时）。

> Gitee 的 `/releases/tag/vX.Y.Z` 详情路由可能跳到源码归档页（只显示 zip/tar.gz）；安装包请从 [Gitee Releases 列表](https://gitee.com/restyhap/relay/releases) 的「下载」区域获取。

## 版本记录

- **0.2.0（2026-12-21）**：模型生命周期与下架确认、运行时 404 不重试并降级到链路下一步、新模型自动发现与候选池。
- **0.2.1（2026-12-23）**：概览拆分「模型不可用」「新增候选」独立滚动模块并支持批量删除、批量引入（免费旗舰模型自动激活，查看后归一为普通已启用）；厂商「重新测试」升级为带厂商级串行保护的真实可用性验证、自动重试与结果持久化，逐模型状态、报错、禁用/删除操作合并进模型表格；新增模型自动实测，`/models` 未列出模型同步为下架状态并支持手动删除。
- **0.2.2（2026-12-23）**：模型状态统一以配置文件为唯一真源（`/models` 为模型列表唯一真实结果，`__relay` 记录新增/下架/自动激活）；厂商按钮收敛为「模型检测」「免费检测」「配置密钥/删除密钥」；模型检测与免费检测均只请求 `/models`，新增/下架/恢复与免费模型均写回配置；列表保留全选/反选/仅免费/仅选中模型/全部模型，仅免费不再改动勾选。
- **0.2.3（2026-12-23）**：模型检测在 `/models` 刷新后恢复真实连通性/可用性验证并写回配置；新增统一收费判定函数 `classify_model_billing` 归一不同厂商价格方言，模型检测过程自动标注免费模型；删除独立免费检测按钮、后台任务与旧 `free_check` 模块。
- **0.2.4（2026-12-24）**：模型探测按模型类型自动切换 chat / 图片 / 视频端点，并在 400/404/405 响应含 `/v1/...` 端点提示时修正地址重试一次；新增额度/计费错误识别，400/402/403 无额度标记为收费模型并保持未判定；配置写入 `__relay.billing`（free/paid）并在表格显示收费徽章。
- **0.2.5（2026-12-24）**：Agnes 视频探测补齐 `mode=text` 等必填参数并支持 `/v1/systemone` 提示修正；保存选择改为纯本地配置写入（移除联网目录同步、超时包装与重复命令）；Cloudflare Workers AI 模型列表改走原生 `/ai/models/search` 分页接口，修复 `/ai/v1/models` 不支持 GET 的问题。
- **0.2.6（2026-12-25）**：Nous Portal 的 API Key 聊天请求自动补齐 `tags`（含 `user=relay`），覆盖模型检测、网关转发、测速、审计、评测等出站请求，修复模型检测返回 `400 missing tags` 只能「未判定」的问题；首页/配置诊断按最新证据显示——晚于历史失败且通过的模型检测会把问题标为已恢复，未解决项按最后一次失败原因归类，不再被旧 403 历史误报成「无权限」；提供 macOS ARM64/Intel、Windows x64（NSIS/MSI）、Linux x64（deb/AppImage）多平台安装包。

## 进度

| 阶段 | 内容 | 状态 |
|---|---|---|
| M0 | 配置发现、JSONC 只读解析、厂商/模型列表 | ✅ |
| M1 | 钥匙串、凭证解析、厂商预设、连通性探测、Schema 校验 | ✅ |
| M2 | 模型目录、同步、旧版评分导入、A/B/C 分层、可解释性 | ✅ |
| M3 | 策略编排、Diff、最小写回、快照/恢复 | ✅ |
| M4 | LiteLLM/JSON 导出、极薄网关（流式/回退/统计） | ✅ |
| M5 | 设置、托盘、自启、启动隐藏、单实例 | ✅ |
| M5 | 签名、公证、自动更新 | ⏳ |

## 已实现

- **配置**：全局/项目发现、JSONC 解析、V1/V2 兼容、密钥脱敏、Schema 校验、空状态创建配置
- **凭证**：加密密钥库（AES-256-GCM，主密钥为应用数据目录内 0600 文件，不触发钥匙串授权）、`{file:}`/`{env:}` 解析、缺失检查、key 文件原子写入（0600）
- **厂商**：50+ 主流端点预设（云端/国内/本地分开）、自定义厂商库、连通性测试、加密保存密钥并导出 0600 文件、写入 provider 片段
- **评分**：模型目录、`/models` 同步、旧版 `~/.config/ai` 导入、A/B/C 分层、贡献瀑布、六维能力
- **策略**：主模型 + 回退链 + small 角色、评分推荐、多策略管理
- **写回**：最小 Diff、预览、冲突检测、快照、恢复、写后校验、自动回滚
- **导出**：LiteLLM YAML、策略 JSON
- **网关**：`/v1/models`、`/v1/chat/completions`、流式、回退、token、统计
- **桌面**：托盘、登录自启、启动隐藏、关闭到托盘、单实例、窗口状态、中英/白天、晚上、跟随系统三档主题

## 品牌

- 概念预览：[`brand/preview.html`](brand/preview.html)（浏览器打开）
- 矢量母版：[`brand/concept-a.svg`](brand/concept-a.svg)（A 三进一）、`concept-b.svg`、`concept-c.svg`
- 托盘模板：[`brand/tray-template.svg`](brand/tray-template.svg)（纯黑 + alpha）
- 已渲染 1024 / 256 / 128 / 64 / 32 / 16 px 与圆角应用图标

## 已确认决策

1. **v1 不自研通用网关**：只做 LiteLLM / Switchyard 导出 + 极薄转发（P2）。
2. **产品名 `Relay`**，bundle id `io.github.resty.relay`（发布前可改）。
3. **Logo 方案 A「三进一」**，曲线汇聚版。
4. **与 cc-switch 共存**：provider 导入 + 写冲突检测。
5. **v1 不做评分预设**：沿用现有 `aa/swe/tb/lcb/eci` 默认口径。

## 一句话结论

配置编辑与 LLM 网关都已是红海；本项目的独立价值在**决策层**：

1. 多源评分 + 可解释（贡献瀑布 / 证据表 / 反事实）
2. 分层路由策略（按任务、成本、上下文、工具调用能力）
3. 全局与项目级配置的安全编译、Diff、快照、回滚
4. 常驻托盘、登录自启、启动隐藏

## 与同类工具的关系

- **cc-switch**：不竞争，提供 provider 导入与写冲突检测。
- **opencode-config-tool**：不做表单覆盖度军备竞赛。
- **LiteLLM / Switchyard**：导出其配置，不自研通用网关。

## 许可

计划 MIT（待确认）。
