# 领域文档

CLI、Core、Dashboard 和 Agent 共用根目录的[术语表](../../GLOSSARY.md)。编写工单、规格、测试或界面文案时，使用表中已有的名称。团队确定新术语或澄清旧词含义后，直接更新该定义。

修改领域行为前，先查阅[架构决策记录](../adr/)中与改动相关的条目。如果方案与已有决策冲突，在提案中引用该记录并说明重新权衡的理由。

当一项选择难以逆转、理由难以从代码看出，且确实权衡过其他方案时，在 `docs/adr/` 按下一个四位序号新增记录，简述背景、决定和理由。

技术背景分别见[主控为何统一发布 Clash 订阅](../adr/0001-publish-one-clash-subscription.md)、[为何由 CLI 托管静态控制台](../adr/0002-serve-dashboard-from-cli.md)、[控制台为何共用查询缓存](../adr/0003-share-dashboard-queries.md)、[控制台如何升级主控](../adr/0004-dashboard-self-upgrade.md)和[后端为何采用 Rust](../adr/0005-rust-backend.md)。
