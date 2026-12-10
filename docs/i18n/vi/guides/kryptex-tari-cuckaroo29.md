---
source_hash: 1a166efa0926
---
# Kryptex Pool (Tari Cuckaroo29) { #kryptex-pool-tari-cuckaroo29 }

[Tạo tài khoản Kryptex](https://pool.kryptex.com/?ref=2444cca8). Dùng tên người dùng đào coin trong Profile.

<small>Liên kết giới thiệu: người duy trì CashPilot có thể nhận hoa hồng từ liên kết này, khoản này giúp CashPilot tiếp tục miễn phí và được duy trì.</small>

Chạy lolMiner trên GPU để đào Tari Cuckaroo29. Kiểm tra số dư trên bảng điều khiển Kryptex.

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

Tải tệp nén xuống và mở cửa sổ lệnh trong thư mục đã lưu tệp.

Thay `MINING_USERNAME` bằng tên người dùng đào coin trong hồ sơ và `Worker1` bằng tên máy đào của bạn. Tên máy đào dùng từ 1 đến 32 ký tự thuộc `A-Z`, `a-z` hoặc `0-9`.

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo CR29 --pool xtm-c29.kryptex.network:8040 \
    --tls on --user MINING_USERNAME/Worker1
```

Kiểm tra số share đã được chấp nhận trong thống kê Kryptex Pool theo tên người dùng đào của bạn.

- Phí phần mềm đào 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a).
- Phí nhóm đào Kryptex 2% (PROP). Mức trả tối thiểu bằng đồng đã đào 200 XTM.
- [Rút tiền từ tài khoản Kryptex](https://www.kryptex.com/en/fees). Qua Lightning, phí rút là 2% và mức rút tối thiểu là 0.00001 BTC. Các phương thức khác có điều kiện riêng.
