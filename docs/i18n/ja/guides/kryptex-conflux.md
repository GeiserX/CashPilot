---
source_hash: c2c0ac63e1b7
---
# Kryptex Pool (Conflux) { #kryptex-pool-conflux }

[Kryptex アカウントを作成](https://pool.kryptex.com/?ref=2444cca8). Pool Workers に表示されるマイニングユーザー名を使います。登録リンクは紹介リンクです。

GPU で lolMiner を実行して Conflux をマイニングします。 Kryptex の残高を手動で入力します。

[ lolMiner 1.98a ](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

`0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270`

```sh
./lolMiner --algo OCTOPUS --pool cfx.kryptex.network:8027 \
  --tls on --user MINING_USERNAME.Worker1
```

[プールのページで受理されたシェアを確認します。](https://pool.kryptex.com/cfx)

- マイナー手数料 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/blob/1.98a/README.md).
- Kryptex Pool の手数料 1% (PPS+). 元の通貨での最低支払額 1 CFX.
- [Kryptex アカウントからの出金](https://www.kryptex.com/en/fees). Lightning で 0.00001 BTC（ほかの方法は異なります）.
