---
source_hash: b7ad84271127
---
# Kryptex Pool (Conflux) { #kryptex-pool-conflux }

[创建 Kryptex 账户](https://pool.kryptex.com/?ref=2444cca8). 使用 Profile 中的挖矿用户名。注册链接为推荐链接。

在 GPU 上运行 lolMiner 来挖掘 Conflux。 请在 Kryptex 仪表板中查看余额。

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

下载压缩包，然后在保存压缩包的目录中打开终端。

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo OCTOPUS --pool cfx.kryptex.network:8027 \
    --tls on --user MINING_USERNAME/Worker1
```

[在矿池页面确认已接受的份额。](https://pool.kryptex.com/cfx)

- 挖矿软件费 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/blob/1.98a/README.md).
- Kryptex 矿池费 1% (PPS+). 原币最低支付额 1 CFX.
- [Kryptex 账户提现](https://www.kryptex.com/en/fees). 通过 Lightning 提现的手续费为 2%，最低提现金额为 0.00001 BTC。其他方式的条件各不相同。
