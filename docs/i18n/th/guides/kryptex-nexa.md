---
source_hash: 263590d1f592
---
# Kryptex Pool (Nexa) { #kryptex-pool-nexa }

[สร้างบัญชี Kryptex](https://pool.kryptex.com/?ref=2444cca8). ใช้ชื่อผู้ใช้สำหรับขุดจาก Pool Workers ลิงก์สมัครเป็นลิงก์แนะนำ

เรียกใช้ lolMiner บน GPU ของคุณเพื่อขุด Nexa ป้อนยอดคงเหลือจาก Kryptex ด้วยตนเอง

[ lolMiner 1.98a ](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

`0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270`

```sh
./lolMiner --algo NEXA --pool nexa.kryptex.network:8026 \
  --tls on --user MINING_USERNAME.Worker1
```

[ตรวจสอบส่วนแบ่งที่พูลยอมรับบนหน้าพูล](https://pool.kryptex.com/nexa)

- ค่าธรรมเนียมโปรแกรมขุด 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/blob/1.98a/README.md).
- ค่าธรรมเนียมพูล Kryptex 3% (PPS+). ยอดจ่ายขั้นต่ำในเหรียญที่ขุด 20000 NEXA.
- [การถอนจากบัญชี Kryptex](https://www.kryptex.com/en/fees). 0.00001 BTC ผ่าน Lightning (วิธีอื่นแตกต่างกัน).
