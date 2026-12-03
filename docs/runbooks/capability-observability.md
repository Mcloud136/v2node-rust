# 能力令牌可观测性 Runbook

## 服务端指标

当前版本不新增 Prometheus exporter（属于本期非目标）。`CapabilityValidator` 维护进程内固定标签计数器，`NodeListener::capability_metrics_snapshot()` 可取快照；监听器每 60 秒写入一次 `capability metrics` 日志，停止时也会写入最终快照。

快照字段与指标映射：

- `requests_total` → `capability_requests_total`
- `token_present_total` → `capability_token_present_total`
- `token_valid_total` → `capability_token_valid_total`
- `accepted_total` → `ws_upgrade_total{result="accepted"}`
- `rejected_total` → `ws_upgrade_total{result="rejected"}`
- `rejections[reason]` → `capability_reject_total{reason}`
- `validation_duration_nanos_total` → `capability_validation_duration_nanoseconds_total`
- `nonce_store_entries` → `capability_nonce_store_entries`
- `nonce_store_capacity` → `capability_nonce_store_capacity`
- `rejections["capacity"]` → `capability_nonce_store_capacity_rejections_total`

`reason` 必须使用固定枚举：

- `missing`
- `duplicate`
- `too_large`
- `malformed`
- `unknown_key`
- `binding_mismatch`
- `time_window`
- `authentication`
- `replay`
- `capacity`
- `early_data`

## 禁止作为指标标签

- secret、token、MAC、nonce；
- 完整 Host/path；
- UUID、设备 ID；
- 原始请求头。

## 日志

生产节点必须将现有 `Log.Level` 设为 `info`；`warn` 会过滤周期快照。切换前备份 `/etc/v2node-rust/config.json`，重启后确认 journald 出现 `capability metrics`。该设置只增加固定标签快照，不记录请求头、Host、path、UUID、token、nonce 或 secret。

允许记录：

- kid、配置版本、模式；
- 固定拒绝原因；
- 耗时与结果。

禁止记录：

- 完整能力令牌；
- HMAC secret；
- nonce 原文；
- 订阅响应正文。

## 采用率门禁取证

在仓库主机对目标节点执行：

```bash
ssh root@<node> 'journalctl -u v2node-rust --since "25 hours ago" --no-pager' \
  | python3 script/capability_adoption.py - --min-samples 1400 \
      --min-span-hours 24 --required-mode Optional
```

脚本只解析周期快照，自动忽略进程重启前的旧计数器段，输出请求增量、有效令牌增量、时间跨度、模式、`token_valid_ratio` 与 `reject_ratio`。退出码 `0` 表示达到 `--min-ratio`（默认 0.95）、样本数、24 小时时间跨度与 `Optional` 模式门禁；退出码 `2` 表示样本不足或门禁未达到。Node-30 需通过 Node-10 跳板。

## 告警建议

- required 模式合法请求拒绝率异常上升；
- nonce 表容量接近上限；
- 配置热更新连续失败；
- WS Upgrade 成功率骤降；
- 单一kid占比长期不下降，可能表示客户端未刷新订阅。
