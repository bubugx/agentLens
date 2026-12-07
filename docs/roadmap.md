# AgentLens 功能路线图

本文档记录基于当前架构评估后确定的功能演进方向与优先级。所有功能均遵循项目既定的隐私承诺：**只处理本机数据、不上传任何内容、会话解析仅提取有限元数据，不保存提示词、消息正文、工具出入参或凭据**。

## 设计边界

AgentLens 是"仪表盘"而不是"遥控器"：可以观测、分析、建议，但不介入 Agent 执行链路。以下能力**明确不在路线图内**：

- 工具调用拦截 / 参数校验 / 人工审批（Human-in-the-Loop）——需要位于执行路径上
- 上下文压缩 / 记忆管理引擎——属于 Agent 运行时组件
- 会话状态快照回放 / 重跑——需要可写的执行环境
- 预算熔断 / 自动中止——只能做到预算**告警**，做不到自动执行
- 远程集中监控 / 多机上报——与"数据留在本机"承诺冲突

## 现状盘点（可复用资产）

| 已有能力 | 代码位置 | 可支撑的新功能 |
| --- | --- | --- |
| 会话文件扫描与元数据提取 | `collector.rs::read_session` | 轨迹解析、token 统计 |
| 文件指纹与稳定性观测 | `collector.rs::fingerprint` + `stable` map | 增量解析、去重 |
| 进程采样 + I/O 证据 + 连续观测 | `process_analysis.rs` | 资源关联分析 |
| 资源历史（按 scope 查询） | `store.rs::resource_history` | 成本趋势、体检报告 |
| 历史存储占用序列 | `store.rs::point` / `history` | 清理 ROI 报告 |
| 操作 journal | `store.rs::journal` | 清理效果追踪、反馈学习 |
| 活动流 | `store.rs::event` / `activity.rs` | 告警、周期报告 |
| 清理策略引擎 | `CleanupPolicy` + `classify`/`cleanup_age`/`cleanup_exclusion` | 自定义规则、ROI 归因 |

## 功能优先级

### Phase 1：数据基础（预计 2–3 周）

#### 1. Token / 成本统计

- **内容**：解析会话文件中的 usage 字段，按 Agent / 会话 / 项目聚合 token 消耗（input / output / cache 分类），展示总量与区间增量。
- **数据源**：Claude Code `~/.claude/projects/**/*.jsonl` 的 `message.usage`；Codex rollout 的 `token_count` 事件。Gemini CLI / OpenCode / Aider 视版本支持情况标注"不支持"。
- **实现要点**：
  - 新增 `usage.rs` 模块，流式解析 jsonl，仅提取数值字段
  - 按文件 `identity`（现有 fingerprint）缓存解析结果与 byte offset，文件未变跳过、变了续读
  - `store.rs` 新增 `session_usage` 表；`AgentSummary` 增加 `tokens` 字段
  - 首次启用仅能从启用时刻起累计，不回溯历史（与现有口径一致）
- **隐私**：只存聚合计数，不存任何消息内容；usage 字段本身不含文本。
- **依赖**：先跑 probe 实测本机会话文件字段格式。

#### 2. Agent 执行轨迹（Trace Viewer）

- **内容**：将单个会话解析为调用树与时间线：主 Agent → 子 Agent（Task 工具）→ 工具/MCP 调用 → 结果回填，标注每跳耗时、循环检测。
- **数据源**：Claude `parentUuid` + `tool_use`/`tool_result` 配对；Codex `response_item`/`event_msg` 的 function_call 记录。
- **实现要点**：
  - 新增 `trajectory.rs`：事件提取（`kind`/`call_id`/`parent_id`/`ts`/`agent_label`），**不存 input/output 内容**，仅存长度与 hash 用于循环检测
  - `store.rs` 新增 `trajectory_nodes`/`trajectory_edges` 表
  - IPC：`list_trajectories` / `get_trajectory(session_id)`
  - UI：`TrajectoryView.vue` 树形时间线 + 耗时甘特条 + 最慢跳高亮
- **分析能力（P1 内做）**：耗时 = 相邻事件时间戳差；循环 = 同 tool_name + 相似 input hash ≥3 次；分支偏航暂不做（启发式误报率高）。
- **隐私**：事件只含结构与时间戳；工具参数/返回值不落盘。

### Phase 2：洞察与反馈（预计 1–2 周）

#### 3. 清理 ROI 报告

- 聚合 `history`（存储序列）+ `operations` journal：周期内清理释放量、各 Agent 增长归因、"哪些类别贡献了最大可回收空间"。
- 展示为 Activity 里的周期事件 + 设置页的统计卡片。

#### 4. Agent 体检卡片

- 聚合已有的 storage / memory / cpu / sessions / processes / reclaimable 为每 Agent 健康度视图：资源占比、异常 session、需关注进程。
- 纯前端聚合 + 现有 IPC，不新增采集。

#### 5. 预算告警（非熔断）

- Settings 增加 `token_budget` / `memory_budget` 阈值；`sample()` 中超阈值写入 Activity 并触发系统通知。
- 明确不做自动中止——超出"仪表盘"边界。

#### 6. 轨迹 ↔ 资源关联

- 按时间对齐轨迹事件与进程采样：定位"哪一步导致内存暴涨 / 哪个工具调用最慢"。
- 需要 Phase 1 的两张表都落地后做。

### Phase 3：按需演进

#### 7. 跨 Agent 对比

- 同一项目（cwd 相同）下不同 Agent 的 token / 耗时 / 工具调用次数对比。依赖 Phase 1 + 2 数据。

#### 8. 失控会话主动发现

- jsonl 增长速率异常（如 1h 涨 >50MB）或轨迹循环模式 → 主动通知。
- 依赖 Phase 1 解析器 + notify 通道。

#### 9. 会话轨迹导出

- 单次任务的轨迹 + 资源曲线导出为自包含 HTML/Markdown（仅元数据，无内容），用于 postmortem。

#### 10. 清理规则自定义层（独立于上面，随时可做）

- `CleanupPolicy` 增加 `customRules`（glob 模式 + KeepForever/KeepDays/AllowCleanup + 优先级）。
- 只影响"值不值得清"，不影响安全底线（稳定观测、nlink、身份校验仍不可绕过）。
- 配套 `rule_impact` 接口显示规则命中数与体积。

## 隐私约束清单（所有功能必须满足）

1. 不保存提示词、消息正文、工具参数/返回值、凭据——轨迹只存结构、时间戳、hash。
2. 解析在本地完成，任何 LLM 辅助分析（若未来引入）必须用本地模型或明确告知用户。
3. 新增表结构默认不含 `data`/`content` 类字段；code review 时对此类字段零容忍。
4. 会话 usage / 轨迹统计的历史口径与现有一致：从功能启用时刻起算，不回填。
5. 导出功能（轨迹 HTML/Markdown）只含元数据与结构，不含任何会话内容。

## 建议的下一步

1. 跑 probe 实测本机 Claude / Codex 会话文件的 usage 与 tool_use 字段格式（决定 Phase 1 可行性上限）。
2. Phase 1 拆成两个独立 commit：token 统计 → 轨迹解析，各自可单独发布。
3. 每个 Phase 完成后更新 CHANGELOG 并在 README 功能表中登记。

## 相关文档

- [实现说明](implementation.md)——当前架构与数据口径
- [桌面应用接入](agent-adoption.md)——自定义 Agent 识别
- [进程分类](interface-refinement-and-process-classification.md)——进程判定规则
- [资源历史与通知](resource-analysis-and-notifications.md)——历史采样与通知机制
- [版本与发布](releases.md)——发布流程
- [更新记录](../CHANGELOG.md)
- [README](../README.md)
