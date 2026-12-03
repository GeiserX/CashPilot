---
source_hash: 30ef1bb808ef
---
# Kryptex Pool (Tari Cuckaroo29) { #kryptex-pool-tari-cuckaroo29 }

[创建 Kryptex 账户](https://pool.kryptex.com/?ref=2444cca8). 使用 Profile 中的挖矿用户名。

<small>推荐链接：CashPilot 维护者可能会从中获得佣金，这有助于让 CashPilot 保持免费并持续维护。</small>

在 GPU 上运行 lolMiner 来挖掘 Tari Cuckaroo29。 请在 Kryptex 仪表板中查看余额。

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

下载压缩包，然后在保存压缩包的目录中打开终端。

将 `MINING_USERNAME` 替换为个人资料中的挖矿用户名，将 `Worker1` 替换为矿机名称。 矿机名称使用 1 到 32 个 `A-Z`、`a-z` 或 `0-9` 字符。

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo CR29 --pool xtm-c29.kryptex.network:8040 \
    --tls on --user MINING_USERNAME/Worker1
```

[在矿池页面确认已接受的份额。](https://pool.kryptex.com/xtm-c29)

- 挖矿软件费 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a).
- Kryptex 矿池费 2% (PROP). 原币最低支付额 200 XTM.
- [Kryptex 账户提现](https://www.kryptex.com/en/fees). 通过 Lightning 提现的手续费为 2%，最低提现金额为 0.00001 BTC。其他方式的条件各不相同。
