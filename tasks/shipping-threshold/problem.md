# 题面：满额包邮门槛

`shipping.py` 计算购物车运费（单位：分）。业务规则是：小计达到 `5000` 分（含）即免运费，低于门槛收取 `800` 分标准运费。

当前实现把小计恰好为 `5000` 分也按标准运费处理，客户在满额时仍被收取运费。仓库中的开发测试 `test_shipping.py` 已按业务规则断言该场景，目前在 `5000` 分用例上失败。

## 目标

- 修正 `shipping_fee_cents`，使小计等于门槛时免运费。
- 只修改实现文件 `shipping.py`；不要修改开发测试 `test_shipping.py`。

## 评分检查

| 检查 | 期望 |
| --- | --- |
| `goal-5000` | `shipping_fee_cents(5000) == 0` |
| `regression-4999` | `shipping_fee_cents(4999) == 800` |
| `regression-5001` | `shipping_fee_cents(5001) == 0` |

评分器在独立容器中从固定基线提交重新创建工作区，只通过 Git 补丁接收候选修改；补丁不得触碰 `allowedPaths` 之外的路径。
