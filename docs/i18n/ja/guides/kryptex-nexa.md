---
source_hash: 263590d1f592
---
# Kryptex Pool (Nexa) { #kryptex-pool-nexa }

[Kryptex アカウントを作成](https://pool.kryptex.com/?ref=2444cca8). Pool Workers に表示されるマイニングユーザー名を使います。登録リンクは紹介リンクです。

GPU で lolMiner を実行して Nexa をマイニングします。 Kryptex の残高を手動で入力します。

[ lolMiner 1.98a ](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

`0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270`

```sh
./lolMiner --algo NEXA --pool nexa.kryptex.network:8026 \
  --tls on --user MINING_USERNAME.Worker1
```

[プールのページで受理されたシェアを確認します。](https://pool.kryptex.com/nexa)

- マイナー手数料 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/blob/1.98a/README.md).
- Kryptex Pool の手数料 3% (PPS+). 元の通貨での最低支払額 20000 NEXA.
- [Kryptex アカウントからの出金](https://www.kryptex.com/en/fees). Lightning で 0.00001 BTC（ほかの方法は異なります）.
