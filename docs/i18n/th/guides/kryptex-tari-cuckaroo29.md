---
source_hash: 1a166efa0926
---
# Kryptex Pool (Tari Cuckaroo29) { #kryptex-pool-tari-cuckaroo29 }

[สร้างบัญชี Kryptex](https://pool.kryptex.com/?ref=2444cca8). ใช้ชื่อผู้ใช้สำหรับขุดจาก Profile

<small>ลิงก์แนะนำ: ผู้ดูแล CashPilot อาจได้รับค่าคอมมิชชันจากลิงก์นี้ ซึ่งช่วยให้ CashPilot ยังคงฟรีและได้รับการดูแลต่อไป</small>

เรียกใช้ lolMiner บน GPU ของคุณเพื่อขุด Tari Cuckaroo29 ตรวจสอบยอดคงเหลือในแดชบอร์ด Kryptex

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

ดาวน์โหลดไฟล์บีบอัด แล้วเปิดเทอร์มินัลในโฟลเดอร์ที่บันทึกไฟล์ไว้

แทนที่ `MINING_USERNAME` ด้วยชื่อผู้ใช้สำหรับขุดจากโปรไฟล์ และแทนที่ `Worker1` ด้วยชื่อเครื่องขุดของคุณ ใช้ตัวอักษรจาก `A-Z` หรือ `a-z` และตัวเลขจาก `0-9` รวม 1 ถึง 32 ตัวสำหรับชื่อเครื่องขุด

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo CR29 --pool xtm-c29.kryptex.network:8040 \
    --tls on --user MINING_USERNAME/Worker1
```

ตรวจสอบแชร์ที่ยอมรับแล้วในสถิติ Kryptex Pool ของชื่อผู้ใช้สำหรับการขุดของคุณ

- ค่าธรรมเนียมโปรแกรมขุด 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a).
- ค่าธรรมเนียมพูล Kryptex 2% (PROP). ยอดจ่ายขั้นต่ำในเหรียญที่ขุด 200 XTM.
- [การถอนจากบัญชี Kryptex](https://www.kryptex.com/en/fees). การถอนผ่าน Lightning มีค่าธรรมเนียม 2% และยอดถอนขั้นต่ำ 0.00001 BTC วิธีอื่นมีเงื่อนไขต่างกัน
