---
source_hash: 30ef1bb808ef
---
# Kryptex Pool (Tari Cuckaroo29) { #kryptex-pool-tari-cuckaroo29 }

[Kryptex アカウントを作成](https://pool.kryptex.com/?ref=2444cca8). Profile に表示されるマイニングユーザー名を使います。

<small>紹介リンク: CashPilot のメンテナーはこのリンクから手数料を得る場合があり、それが CashPilot を無料で維持・保守する助けになります。</small>

GPU で lolMiner を実行して Tari Cuckaroo29 をマイニングします。 Kryptex のダッシュボードで残高を確認します。

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

アーカイブをダウンロードし、保存先のフォルダでターミナルを開きます。

`MINING_USERNAME` をプロフィールのマイニングユーザー名に、`Worker1` をマイニング機器の名前に置き換えます。 機器の名前には `A-Z`、`a-z`、`0-9` の文字を1〜32文字使います。

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo CR29 --pool xtm-c29.kryptex.network:8040 \
    --tls on --user MINING_USERNAME/Worker1
```

[プールのページで受理されたシェアを確認します。](https://pool.kryptex.com/xtm-c29)

- マイナー手数料 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a).
- Kryptex Pool の手数料 2% (PROP). 元の通貨での最低支払額 200 XTM.
- [Kryptex アカウントからの出金](https://www.kryptex.com/en/fees). Lightning の出金手数料は 2%、最低出金額は 0.00001 BTC です。他の方法では条件が異なります。
