---
source_hash: 30ef1bb808ef
---
# Kryptex Pool (Tari Cuckaroo29) { #kryptex-pool-tari-cuckaroo29 }

[Kryptex 계정 만들기](https://pool.kryptex.com/?ref=2444cca8). Profile의 채굴 사용자 이름을 사용하세요.

<small>추천 링크: CashPilot 관리자가 이 링크로 수수료를 받을 수 있으며, 이는 CashPilot을 무료로 유지하고 계속 관리하는 데 도움이 됩니다.</small>

GPU에서 lolMiner를 실행해 Tari Cuckaroo29을 채굴하세요. Kryptex 대시보드에서 잔액을 확인하세요.

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

압축 파일을 내려받고 파일을 저장한 폴더에서 터미널을 엽니다.

`MINING_USERNAME`을 프로필의 채굴 사용자 이름으로, `Worker1`을 채굴 장비 이름으로 바꿉니다. 장비 이름에는 `A-Z`, `a-z`, `0-9` 중에서 1~32자를 사용합니다.

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo CR29 --pool xtm-c29.kryptex.network:8040 \
    --tls on --user MINING_USERNAME/Worker1
```

[풀 페이지에서 승인된 작업을 확인하세요.](https://pool.kryptex.com/xtm-c29)

- 채굴기 수수료 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a).
- Kryptex Pool 수수료 2% (PROP). 채굴한 코인의 최소 지급액 200 XTM.
- [Kryptex 계정 출금](https://www.kryptex.com/en/fees). Lightning 출금 수수료는 2%이며 최소 출금액은 0.00001 BTC입니다. 다른 방식은 조건이 다릅니다.
