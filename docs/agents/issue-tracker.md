# GitHub Issues

需求、缺陷、规格和实现工单统一记录在 [imal1/MioBridge Issues](https://github.com/imal1/MioBridge/issues)。

- 读工单和讨论用 `gh issue view <number> --comments --repo imal1/MioBridge`。同时需要正文时，用 `--json title,body,comments,labels`。
- 发布规格或工单用 `gh issue create --repo imal1/MioBridge --title "..." --body-file <file>`。拆出的实现工单关联到父工单，先后依赖使用 GitHub 的 **blocked by** 关系。
- 领取工单前检查仍处于打开状态的阻塞项。实现与验收证据通过 PR 关联原工单。

PRs as a request surface: no.

## 路线图与工单

**已确认的近期方向。** 下一版优先打通“添加来源 → 更新本站订阅 → 客户端导入 → 失败后诊断与恢复”。实例继续由一位管理员维护，客户端输出沿用 [Clash/mihomo 订阅](../adr/0001-publish-one-clash-subscription.md)。实例继续使用一个共享订阅链接。

**模板与线路的验收约定**（[模板编辑 #62](https://github.com/imal1/MioBridge/issues/62)、[线路目录 #63](https://github.com/imal1/MioBridge/issues/63)、[模板选择 #64](https://github.com/imal1/MioBridge/issues/64)、[连通性 #65](https://github.com/imal1/MioBridge/issues/65)、[自动选择 #66](https://github.com/imal1/MioBridge/issues/66)、[策略组 #67](https://github.com/imal1/MioBridge/issues/67)、[规则包 #68](https://github.com/imal1/MioBridge/issues/68)、[粘贴来源 #69](https://github.com/imal1/MioBridge/issues/69)）

- 外部源单次抓取限时 10 秒。失败时显示来源、超时原因和上次成功时间；距上次成功不超过 72 小时的已发布节点可与其他来源的新节点一起发布。超过时限则排除该来源。数量突降时发布实际结果并提示差异，所有来源采集失败且无可用缓存时保留上一份订阅。
- Dashboard 的编辑目标始终是 `template.user.yaml`。以服务器上最新有效的文件内容为准。若管理员在服务器上改动或删除了 DNS 等页面管理范围以外的字段，保存节点、策略组或规则时沿用该字段在最新文件中的状态，包括缺省状态。仅当整份文件缺失、不可读或 YAML 无效时，直接以系统默认模板初始化页面。打开页面只读；系统默认模板是只读基准，也用于恢复预置策略组。
- Dashboard 模板页只维护节点、策略组、规则三个维度，通过勾选生成完整 Clash 模板，提供校验和结果预览。先选进入本站订阅的代理节点，再从这批节点中为各策略组选成员。预置策略组可勾选或删除。重置策略组时提示覆盖范围，直接恢复系统自带的策略组配置。管理员也可新建组，选择工作方式并勾选成员。
- 规则按场景打包。管理员勾选规则包并指定目标策略组，可用表单添加优先匹配的单条例外；兜底规则最后匹配。每个规则包提供可打开的提示，展示包内具体规则。
- 在外部订阅源管理页刷新线路清单，模板页使用已有清单。以单条线路为单位勾选及分配策略组；同名且连接不同的线路独立显示，勾选状态独立于名称和导出序号。上游仅更换现有线路的密码或 UUID 时，刷新该线路的凭据，保留手动勾选状态和策略组归属；后续连通性检测和订阅生成使用新凭据。
- 外部源刷新并解析成功后，由主控通过各条可检测的线路访问同一测试地址，收到预期的 HTTP 204 即为连通。页面显示检测位置、时间与结果；未执行检测时显示「未检测」。
- 缺少手动选择时，线路实测连通则默认纳入本站订阅，实测不通则默认排除。管理员明确勾选或取消后，以手动选择为准，刷新仍更新检测结果。策略组成员由管理员指定。
- 刷新成功并确认上游已删除的节点，直接从可选清单、模板选择及各策略组成员中移除；这类删除本身不阻止发布。上游响应只解析出部分线路时保留上一次有效清单，仅检测暂时不通时保留管理员指定的组归属。组成员删空时按管理员的实际选择生成，由管理员决定是否补选节点；系统不自动填入 REJECT 或改用其他线路。抓取超时按前述缓存策略处理。
- 「保存模板」将校验通过的编辑结果写入 `template.user.yaml`（首次保存时创建），供下次手动或定时更新使用。顶栏「生成订阅」先保存当前模板草稿，再立即生成；仅在生成成功后替换已发布的订阅文件。

原路线图的方向是先让单管理员通过 Mio Garden 完成自托管运维。早期列为「进行中」的任务页后来归入「订阅」和「管理」两个入口。CLI 托管 HTTP 路由，Core 管理业务逻辑；界面沿用 Botanical Garden 设计约定。2.0 将分发地址收敛为 `/clash.yaml`，保留公开的 `/health`。[仓库约定](../../AGENTS.md) · [订阅格式决策](../adr/0001-publish-one-clash-subscription.md)

下表保留原规划编号。发布版本和规划编号后来出现分歧；例如，上游订阅源在 1.4.0 发布。表中的候选项沿用原需求，实际排期以 GitHub Issues 为准。

| 原里程碑 | 已有依据与后续范围 |
| --- | --- |
| v0.1 订阅转换 | mihomo 转换、产物生成和控制台构成最初的可用版本。[项目手册](../../README.md) |
| v0.2 协作与知识留存 | 当时引入贡献说明和项目记忆；现由 Matt 工作流、共享词表和 ADR 承接。[工程入口](../../CLAUDE.md#agent-skills) |
| v1.0 分布式控制面 | 主控汇总、子节点 Agent、HMAC 检查和远端部署建立了自托管基线。[部署验收](../../packages/e2e/tests/dashboard/nodes-deploy.spec.ts) |
| v1.1 认证与 API 密钥 | 当时暂缓；现有管理员登录、会话以及独立的管理员和订阅令牌。多用户和面向多个调用方的密钥管理仍属原规划的后续范围。[登录验收](../../packages/e2e/tests/dashboard/password-auth.spec.ts) |
| v1.2 在线配置 | 管理 API 保留校验、原子保存、备份恢复、脱敏导出和导入预览。v2.1.4 起通过 CLI 修改配置，旧配置页书签跳转到管理首页。[配置契约](../../packages/e2e/tests/dashboard/config-api-boundaries.spec.ts) |
| v1.3 来源管理 | 已有受管内核、外部 URL、来源状态、去重与节点改名。粘贴的链接可保存为具名来源，可编辑、停用或删除，参与后续更新。文件上传暂缓。保存前逐源测试、延迟与失败原因、通用筛选仍是原规划候选。[外部源验收](../../packages/e2e/tests/dashboard/external-sources.spec.ts) |
| v1.4 输出定制 | 现有自定义模板、mihomo 校验、Clash 下载、订阅 URL 和二维码。Dashboard 的三维勾选、预览和保存行为见上方验收目标。多个内置模板仍是原规划候选。[发布与模板](../../README.md#来源模板与发布) |
| v1.5 可观测性 | 已有日志筛选、任务历史、24h／7d／30d 指标和 Webhook 投递记录。原规划中的可配置告警规则应单独验收。[控制台验收](../../packages/e2e/tests/dashboard/subscription-config-observability.spec.ts) |
| v1.6 API 一致性 | 动态 OpenAPI 3.1、请求校验、统一响应、请求 ID 和写操作幂等键已有实现。[路由契约](../../packages/cli/src/dashboard/server/applicationRoutes.ts) · [集成测试](../../packages/integration/) |
| v1.7 性能与缓存 | 已有来源缓存、发布锁和任务历史清理；原规划还提出产物缓存，须与来源缓存分别验收。[发布逻辑](../../packages/core/src/artifacts/artifactService.ts) · [任务生命周期](../../packages/cli/src/operations/subscriptionJobs.ts) |
| v1.8 生产质量 | 单元、集成、浏览器端测和 Linux systemd 检查已进入 CI；覆盖率报告已上传，现行 V8 配置未设最低阈值。[CI](../../.github/workflows/ci.yml) · [覆盖率配置](../../vitest.coverage.config.ts) |

**Agent 身份与权限分离**是原路线图中独立于版本表的计划。已有服务回执、显式迁移及失败回滚。后续规格需分别核对 SSH 登录用户、Agent 运行用户和内核操作权限；验证更换 SSH 凭据时安装归属稳定，安装回执可定位用户、绝对路径和服务单元。原验收条件还包括通过 HMAC 接口原子更新配置、明确免特权／委派 sudo／受限本地助手／外部托管模式，以及用节点、安装和运行身份、版本及单次部署标识验收。

**原先暂缓**的是多用户、配额、计费、插件市场和托管平台能力。**远期设想**包括 Docker 镜像及容器一键安装、多语言界面与文档、更多协议解析器和 Clash 模板市场。需要推进其中一项时，先核对现有实现，再把目标、验收条件和依赖记入对应工单。

追溯已交付功能时，可按工单查对应的目标和验收讨论。[管理员登录 #54](https://github.com/imal1/MioBridge/issues/54) · [外部来源 #55](https://github.com/imal1/MioBridge/issues/55) · [订阅首页 #56](https://github.com/imal1/MioBridge/issues/56) · [来源管理 #57](https://github.com/imal1/MioBridge/issues/57) · [组件与交互 #58](https://github.com/imal1/MioBridge/issues/58)
