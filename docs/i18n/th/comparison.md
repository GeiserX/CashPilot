---
source_hash: db2bae11fa9c
---

# CashPilotClub เทียบกับเครื่องมืออื่น { #how-cashpilot-compares }

หน้านี้เปรียบเทียบ CashPilotClub กับโปรเจกต์เปิดอื่น ๆ ที่รันแอปรายได้แบบพาสซีฟหลายตัวใน Docker เราตรวจสอบทุกโปรเจกต์เมื่อวันที่ 2026-12-09: commit และรุ่นล่าสุด จำนวนดาว และผู้ให้บริการที่เลิกให้บริการแล้วซึ่งโปรเจกต์ยังเริ่มอยู่ ในวันเดียวกันเรายังอ่านทุกช่องของ IGM และ CashFactory ซ้ำอีกครั้ง คอลัมน์ของ money4band และ HA add-ons อธิบายรุ่นที่ระบุไว้ด้านล่าง ซึ่งเราอ่านเมื่อวันที่ 2026-11-04 เราอ่านคอลัมน์ของ CashPilotClub เมื่อวันที่ 2026-11-28 และของ InternetIncome เมื่อวันที่ 2026-12-09 ทุกช่องที่เกี่ยวกับโปรเจกต์อื่นลิงก์ไปยังไฟล์ที่เป็นที่มา ณ commit ที่ระบุแน่นอน เพื่อให้ตรวจสอบเองได้ หากช่องใดผิดหรือล้าสมัย โปรด [เปิด issue](https://github.com/GeiserX/CashPilot/issues)

## โปรเจกต์ที่เปรียบเทียบ { #projects-compared }

| โปรเจกต์ | สิ่งที่เราตรวจสอบ | ดาว ณ 2026-12-09 | สัญญาอนุญาต |
|---|---|---|---|
| [money4band][m4b-tree] | รุ่น 5.0.0, commit ของแท็ก `af9d903` (2026-07-25) | 476 | GPL-3.0 |
| [income-generator][igm-tree] (IGM) | รุ่น 3.0.0-beta.10, commit ของแท็ก `79f0193` (2026-12-04) รวมถึงสิ่งที่ README อ้างเกี่ยวกับไบนารีปิดของโปรเจกต์ | 245 | กรรมสิทธิ์เฉพาะ, [สัญญาอนุญาตของตัวเอง v1.4][igm-license] |
| [InternetIncome][ii-tree] | `main` ที่ `91c3389` (2026-12-07) | 259 | ไม่มีไฟล์ LICENSE [README][ii-license] อนุญาตให้คัดลอกต้นฉบับ แต่ห้ามแจกจ่ายสำเนาที่แก้ไข |
| [CashFactory][cf-tree] | `main` ที่ `0ff4bd0` (2025-04-08) | 410 | ไฟล์ [LICENSE][cf-license-file] เป็น GPL-3.0 แต่ [README][cf-license] ห้ามแจกจ่ายสำเนาที่แก้ไข |
| [home-assistant-passive-income][ha-tree] (HA add-ons) | รุ่น 2.0.6, `bf4b9f4` (2026-11-03) | 106 | Unlicense |
| CashPilotClub | แคตตาล็อกปัจจุบันบน `main`: ตัวเลขในคอลัมน์ของ CashPilotClub สร้างขึ้นโดยอัตโนมัติ จึงเปลี่ยนไปทุกครั้งที่แคตตาล็อกเปลี่ยน | 91 | GPL-3.0 |

ขณะที่เราตรวจสอบ money4band มีโค้ดสองสาย branch เริ่มต้น `main` (`3bfafb1`) เป็นโค้ด 4.x และรุ่น 5.0.0 สร้างจากประวัติที่แยกต่างหาก หลังจากนั้น `main` ได้เปลี่ยนไปเป็น 5.x แล้ว ปัจจุบันอยู่ที่ `de001e9` (2026-11-23) ซึ่งอยู่หลังรุ่น 5.1.2 สาม commit หน้านี้เปรียบเทียบรุ่น 5.0.0

เว็บ UI การจัดการกลุ่มเครื่อง และไบนารีตัวติดตั้งของ IGM เป็นโค้ดปิดและไม่อยู่ในที่เก็บโค้ด ช่องใดที่ขึ้นอยู่กับส่วนเหล่านี้จะระบุว่า "README อ้าง" และลิงก์ไปยังบรรทัดใน README ส่วนอื่นทั้งหมดในคอลัมน์ของ IGM มาจาก shell script และไฟล์ compose ในที่เก็บโค้ด

ที่ไม่ได้รวมไว้: [earning-machine](https://github.com/jf-m/earning-machine) และ [passiveMachine](https://github.com/Xpl0itU/passiveMachine) ไม่มี commit เลยตั้งแต่ปี 2024 การค้นหาบน GitHub ไม่พบโปรเจกต์อื่นที่ยังดูแลอยู่และรันแอปมากกว่าหนึ่งตัว มีเพียงอิมเมจแอปเดี่ยว

## ฉบับย่อ { #short-version }

- **InternetIncome, money4band, IGM และ CashPilotClub ตั้งแต่ v1.69.0 หารายได้จากหลาย IP ผ่านพร็อกซีได้** สามโปรเจกต์แรกรันแต่ละแอปหนึ่งครั้งต่อหนึ่งพร็อกซี และพร็อกซีเป็นฟีเจอร์หลักของ InternetIncome ส่วน CashPilotClub รันสำเนาเพิ่มของบริการที่ติดตั้งใช้งานบนเวิร์กเกอร์อยู่แล้ว แต่ละสำเนาผ่านพร็อกซี SOCKS5, HTTP CONNECT หรือ Tailscale exit node ([สำเนาผ่านพร็อกซี](proxies.md))
- **InternetIncome เริ่มแอปได้ 25 ตัว IGM เริ่มได้ 20 ตัว และเวิร์กเกอร์ของ CashPilotClub เริ่มได้ <!-- n:docker -->31<!-- /n --> ตัว** CashPilotClub ติดตามบริการโดยรวมได้มากกว่า (<!-- n:live -->63<!-- /n -->) เพราะติดตามบริการแบบส่วนขยายเบราว์เซอร์ เดสก์ท็อป และ GPU ที่ไม่ได้รันเองด้วย ตั้งแต่ v1.64.0 ยังรันอิมเมจใดก็ได้ที่ระบุเป็น [บริการแบบกำหนดเอง](custom-services.md)
- **money4band และ IGM เคลมรางวัลรายวันให้ แต่ CashPilotClub ไม่ทำ** money4band และ IGM อัปเดตอิมเมจแอปให้เป็นปัจจุบันด้วย Watchtower ใน money4band นั้น Watchtower ถือ Docker socket ไว้ ส่วนใน IGM จะผ่าน socket proxy เมื่อ IGM Guard สลับให้แล้ว และถือ socket ไว้เองเมื่อ Guard ปิดอยู่ ตั้งแต่ v3.2.1 CashPilotClub มีการตรวจสอบรายวันของตัวเอง ผ่าน socket proxy ของตัวเอง การติดตั้งใหม่จะอัปเดตเองโดยอัตโนมัติ ส่วนการติดตั้งที่อัปเกรดแล้วจะเริ่มต้นโดยปิดการตรวจสอบไว้ การตรวจสอบนี้ข้ามอิมเมจที่ปักหมุดด้วย digest เมื่อ build ใหม่ล้มเหลว จะเริ่มคอนเทนเนอร์เดิมอีกครั้ง และแจ้งให้ทราบหากขั้นตอนนั้นล้มเหลวด้วย
- **CashPilotClub เป็นโปรเจกต์เดียวในที่นี้ที่อ่านยอดคงเหลือจากบัญชีผู้ให้บริการและเก็บประวัติไว้** money4band 5.0.0 แสดงค่าประมาณจากแคตตาล็อกของตัวเอง ไม่ใช่จากบัญชี ส่วนโปรเจกต์อื่นลิงก์ไปยังแดชบอร์ดของผู้ให้บริการแต่ละราย
- **CashPilotClub เป็นโปรเจกต์โอเพนซอร์สเดียวในที่นี้ที่มี UI เดียวสำหรับหลายเซิร์ฟเวอร์** README ของ IGM อ้างว่ามีการจัดการกลุ่มเครื่อง แต่โค้ดนั้นอยู่ในไบนารีปิด
- **CashPilotClub (ตั้งแต่ v1.70.0) และ IGM (ตั้งแต่ 3.0.0-beta.10, 2026-12-04) กันคอนเทนเนอร์แอปหารายได้ออกจาก LAN เป็นค่าเริ่มต้น โดยมีข้อจำกัด** ใน IGM ค่าเริ่มต้นนี้ครอบคลุมการติดตั้งใหม่และการติดตั้งที่ยังไม่มีแอปของ IGM การติดตั้งที่รันแอปของ IGM อยู่แล้วจะยังปิดอยู่จนกว่าจะเปิด IGM Guard ([บันทึกประจำรุ่น][igm-release], [โค้ด][igm-guard-mode]) ใน CashPilotClub จะเปิดสำหรับการติดตั้งใหม่ และสำหรับการติดตั้งที่อัปเกรดแล้วซึ่งไม่มีแอปหารายได้อยู่บน bridge เริ่มต้นของ Docker การติดตั้งที่อัปเกรดแล้วซึ่งแอปหารายได้อยู่บน bridge นั้นอยู่แล้วจะยังคงไว้ที่นั่นจนกว่าจะเปิดการแยก และเครือข่ายที่ระบุใน `CASHPILOT_CONTAINER_NETWORK` จะไม่ได้รั้วกั้นจาก CashPilotClub ([การแยก](isolation.md#modes)) ตั้งแต่ 2.0.7 Mysterium ก็รันหลังรั้วกั้นด้วย โหนดที่ติดตั้งใช้งานด้วย 2.0.6 หรือก่อนหน้าจะอยู่บนเครือข่ายของโฮสต์โดยไม่มีรั้วกั้น จนกว่าจะติดตั้งใช้งานใหม่ ([Mysterium หลังรั้วกั้น](mysterium-fence.md))
- **โปรเจกต์อื่นทุกโปรเจกต์ในที่นี้ยังเริ่ม IPRoyal Pawns ซึ่งยุติการแชร์แบนด์วิดท์ในปี 2026 ([Pawns][pawns-end])** IGM ยังเสนอผู้ให้บริการที่เลิกให้บริการแล้ว 5 ราย InternetIncome 4 ราย money4band 5.0.0 3 ราย (1 รายใน 5.1.2) CashFactory 2 ราย และ HA add-ons 1 ราย ([แถวด้านล่าง](#side-by-side)) CashPilotClub มีแคตตาล็อกที่ได้รับการดูแล: ซ่อนผู้ให้บริการทุกรายที่ทำเครื่องหมายว่าเลิกให้บริการแล้ว และปฏิเสธการติดตั้งใช้งาน [บริการที่ยุติแล้ว](discontinued-services.md) ให้เหตุผลของส่วนใหญ่ในกลุ่มนี้ มีการตรวจสอบรายสัปดาห์ที่มองหาลิงก์ของผู้ให้บริการที่ใช้งานไม่ได้แล้ว ([workflow][cp-liveness])

## เทียบกันทีละด้าน { #side-by-side }

คอลัมน์ของ CashPilotClub อธิบายแคตตาล็อกปัจจุบันบน `main` ไม่ใช่รุ่นใดรุ่นหนึ่ง: ตัวเลขในคอลัมน์นี้สร้างจากแคตตาล็อก ดังนั้นในช่วงระหว่างรุ่น ตัวเลขอาจอธิบายโค้ดที่ยังไม่ได้เผยแพร่ แต่ละช่องของคอลัมน์นี้สั้น ส่วน [หมายเหตุใต้ตาราง](#cashpilot-notes) มีรายละเอียดและลิงก์ไปยังโค้ด คอลัมน์อื่นอธิบาย commit ในตารางด้านบน

| | CashPilotClub | money4band 5.0.0 | IGM | InternetIncome | CashFactory | HA add-ons |
|---|---|---|---|---|---|---|
| แอปที่เริ่มได้ (ดู [วิธีที่เรานับ](#how-we-counted)) | <!-- n:docker -->31<!-- /n --> รันโดยเวิร์กเกอร์ รวมถึง [อิมเมจแบบกำหนดเอง](custom-services.md) ติดตามทั้งหมด <!-- n:live -->63<!-- /n --> | 15 ([แคตตาล็อก][m4b-catalog]) README ระบุ 35 ซึ่ง [รวม][m4b-readme-35] แอปของชุมชนและแอปที่เลิกใช้แล้ว | 20 ([apps.json][igm-apps]) | 25 ([สคริปต์][ii-script]) | 11 ([ไฟล์ compose][cf-compose]) | 10 ([โฟลเดอร์ add-on][ha-tree]) |
| ผู้ให้บริการที่เลิกให้บริการแล้วแต่ยังเริ่มอยู่ (ดู [วิธีที่เรานับ](#how-we-counted)) | ไม่มี ผู้ให้บริการที่ทำเครื่องหมายว่าเลิกให้บริการ ใช้งานไม่ได้ หรือถูกถอดออก จะถูกซ่อนและถูกปฏิเสธเมื่อติดตั้งใช้งาน ([โค้ด][cp-undeployable]) | 3 จาก 15: IPRoyal Pawns, BearShare และ PacketShare ([แคตตาล็อก][m4b-catalog]) รุ่น 5.1.2 ถอด BearShare และ PacketShare ออก และยังเริ่ม Pawns อยู่ ([5.1.2][m4b-512-pawns]) | 5 จาก 20 ใน `apps.json`: Pawns, Peer2Profit, SpeedShare, GagaNode และ WizardGain ([แอป][igm-apps]) ไฟล์ compose ยังกำหนด BearShare และ PacketShare ไว้ด้วย รวมทั้งหมด 7 ([compose][igm-bearshare], [compose][igm-packetshare]) | 4 จาก 25: Pawns, PacketShare, Peer2Profit และ WizardGain ([สคริปต์][ii-pawns], [2][ii-packetshare], [3][ii-p2p], [4][ii-wizardgain]) บล็อก Depin ยังเข้าสู่ระบบ Gradient ด้วย ซึ่งรางวัลของโหนดสิ้นสุดไปในเดือนสิงหาคม 2025 ([สคริปต์][ii-depin]) | 2 จาก 11: Pawns และ Peer2Profit ([compose][cf-dead]) | 1 จาก 10: Pawns ([add-on][ha-pawns]) |
| วิธีติดตั้ง | Docker Compose: UI หนึ่งตัว และเวิร์กเกอร์บนแต่ละเซิร์ฟเวอร์ ([กลุ่มเครื่อง](fleet.md)) | Python CLI หรือไบนารีที่ build ไว้แล้วซึ่งเขียนไฟล์ compose ([รุ่น][m4b-tree]) | ตัวติดตั้ง `curl \| sh` ([README][igm-install]) ที่ดาวน์โหลดไบนารีปิด ซึ่งตรวจสอบกับไฟล์ SHA256SUMS จากรุ่นเดียวกันเท่านั้น ([ตัวติดตั้ง][igm-installer-sums]) | bash script ไฟล์เดียวยาว 1,788 บรรทัดที่เรียก `sudo docker run` ([สคริปต์][ii-script]) | ไฟล์ compose แบบคงที่ และ `setup.sh` ที่รันด้วย sudo ([setup][cf-setup]) | ที่เก็บ add-on ของ Home Assistant ต้องใช้ Home Assistant OS หรือ Supervised |
| หลายเซิร์ฟเวอร์ มุมมองเดียว | ได้ ([กลุ่มเครื่อง](fleet.md)) | ไม่ได้ หนึ่ง stack ต่อหนึ่งอุปกรณ์ | README อ้างว่าได้ อยู่ในไบนารีปิด ([README][igm-features]) | ไม่ได้ | ไม่ได้ | ไม่ได้ |
| หลายพร็อกซีหรือหลาย IP | ได้ ผ่านพร็อกซี SOCKS5, HTTP CONNECT หรือ Tailscale exit node ([สำเนาผ่านพร็อกซี](proxies.md), [หมายเหตุ](#cashpilot-notes)) | ได้ ([README][m4b-features], [โค้ด][m4b-multiproxy]) | ได้ ([README][igm-features], [compose][igm-proxy]) | ได้ เป็นฟีเจอร์หลัก ([README][ii-readme-top]) | ไม่ได้ | ไม่ได้ |
| รายได้ | ตัวเก็บข้อมูล <!-- n:collectors -->21<!-- /n --> ตัวอ่านยอดคงเหลือจากบัญชีผู้ให้บริการของคุณและเก็บประวัติไว้ | ค่าประมาณจากช่วงในแคตตาล็อก ไม่ใช่ข้อมูลบัญชี ([โค้ด][m4b-earnings]) | ไม่พบในสคริปต์ | ไม่มี | ไม่มี | ไม่มี |
| การจ่ายเงิน | เสนอรายการจ่ายเงินเมื่อยอดคงเหลือลดลง และบันทึกเมื่อยืนยัน ([schema][cp-payouts]) | ไม่มี | ไม่มี | ไม่มี | ไม่มี | ไม่มี |
| การเคลมรางวัลรายวัน | ไม่มี | มี ใช้ sidecar ([README][m4b-features]) | มี ([README][igm-features], [compose][igm-sidecars]) | ไม่มี | ไม่มี | ไม่มี |
| ข้อมูลรับรองขณะจัดเก็บ | เข้ารหัส (Fernet) ในฐานข้อมูลของ UI ตั้งแต่ v3.1.0 คีย์สามารถอยู่นอกโฟลเดอร์ข้อมูลได้ ในรูป Docker secret หรือจากตัวจัดการความลับ (secret manager) ([หมายเหตุ](#cashpilot-notes)) | เข้ารหัส (Fernet) ไฟล์คีย์อยู่ในไดเรกทอรีข้อมูล ([โค้ด][m4b-crypto]) | เข้ารหัส (AES-256 ด้วย openssl) ไฟล์คีย์อยู่ข้าง vault ([โค้ด][igm-encryptor]) | ข้อความธรรมดาใน `properties.conf` รหัสผ่านบางรายการส่งเป็นอาร์กิวเมนต์ของ `docker run` ([สคริปต์][ii-password-arg]) | ข้อความธรรมดาใน `.env` ([ไฟล์][cf-env]) | ตัวเลือกของ add-on ซึ่ง Supervisor จัดเก็บใน `/data/options.json` ([เอกสาร HA][ha-options]) |
| การตั้งค่าคอนเทนเนอร์แอปหารายได้ | ตัด capability ออก ยกเว้นที่แคตตาล็อกอนุญาต, `no-new-privileges`, จำกัดจำนวน pids, ปฏิเสธ privileged ([หมายเหตุ](#cashpilot-notes)) | `no-new-privileges` ในทุกบริการที่ไม่ใช่ privileged ([โค้ด][m4b-nnp]) คอนเทนเนอร์พร็อกซีเป็น privileged พร้อม `NET_ADMIN` ([เทมเพลต][m4b-tun]) | ไม่ได้ตั้งค่าใดในบริการแอป Mysterium ได้ `NET_ADMIN` ([compose][igm-hosting-myst]) คอนเทนเนอร์พร็อกซีได้ `NET_ADMIN` พร้อม `no-new-privileges` และจำกัดจำนวน pids ([compose][igm-proxy]) | Ebesucher รันด้วย `seccomp=unconfined` ([สคริปต์][ii-seccomp]) คอนเทนเนอร์พร็อกซีและ Mysterium ได้ `NET_ADMIN` | ไม่ได้ตั้งค่าใด | ไม่มี add-on ใดขอ privileged, host network หรือการเข้าถึง Docker API ([ตัวอย่างการกำหนดค่า][ha-config]) |
| Docker socket ถูก mount เข้า | socket proxy ซึ่งกรองทุกการเรียก และคอนเทนเนอร์ที่รันครั้งเดียวเมื่อย้ายการติดตั้งรุ่นเก่า ([หมายเหตุ](#cashpilot-notes)) | Watchtower ([เทมเพลต][m4b-watchtower]) | เมื่อเปิด IGM Guard ซึ่งเป็นค่าเริ่มต้นสำหรับการติดตั้งใหม่: socket proxy (sockguard) บนเครือข่ายภายใน ซึ่ง Watchtower เรียกใช้ ([compose][igm-sockguard]) หากการสลับนั้นล้มเหลว IGM จะแจ้งให้ทราบ และ Watchtower จะยังใช้ socket ดิบ ([โค้ด][igm-guard-switch]) เมื่อปิด Guard: Watchtower พร้อม socket ดิบ ([compose][igm-watchtower-raw]) ระบบไฟล์ root ของ Watchtower เป็นแบบอ่านอย่างเดียว และตั้งค่า `no-new-privileges` ([compose][igm-watchtower]) | คอนเทนเนอร์ผู้ช่วยรีสตาร์ตสี่ตัว ([สคริปต์][ii-sock-helper]) และ Watchtower ([สคริปต์][ii-watchtower]) | Portainer ซึ่งเผยแพร่บนพอร์ต 8000, 9000 และ 9443 บนทุกอินเทอร์เฟซ ([compose][cf-portainer]) และ Watchtower สองตัว ([compose][cf-watchtower-ps], [compose][cf-watchtower-efm]) | ไม่มี |
| แท็กอิมเมจ | อิมเมจแอปหารายได้ทุกตัวในแคตตาล็อกที่เวิร์กเกอร์ติดตั้งใช้งานได้ (<!-- n:digest_pinned -->31<!-- /n --> จาก <!-- n:docker -->31<!-- /n -->) ปักหมุดด้วย digest และมีการทดสอบคอยตรวจสอบ ([การทดสอบ][cp-pin-test]) [บริการแบบกำหนดเอง](custom-services.md) ใช้แท็กที่ไม่มี digest ได้ | อิมเมจแอปทั้ง 15 ใช้ `:latest` ([ตัวอย่าง][m4b-image]) คอนเทนเนอร์พร็อกซีปักหมุดที่ v2.6.0, Watchtower ที่ `:1` | ส่วนใหญ่ไม่มีแท็ก Docker จึงใช้ `latest` ([compose][igm-hosting]) มีบางแอปที่ได้แท็กจาก `apps.json` เช่น `:alpine` ของ EarnApp บนทุกแพลตฟอร์ม และแท็ก ARM ของ Traffmonetizer ([แอป][igm-apps]) | ส่วนใหญ่ `:latest` ([ตัวอย่าง][ii-seccomp]) EarnApp `:lite`, Honeygain ปักหมุดที่ 0.6.6 เมื่อผ่านพร็อกซีบน amd64 ([สคริปต์][ii-honeygain]) Traffmonetizer ใช้แท็กแยกตามสถาปัตยกรรมบน ARM, Watchtower `:nightly` | `:latest` หรือไม่มีแท็ก ยกเว้น EarnApp `:lite` ([compose][cf-compose]) | หนึ่งเวอร์ชันต่อ add-on ปรับขึ้นโดยงาน CI รายวัน ([workflow][ha-bump], [ตัวอย่าง][ha-dockerfile]) |
| การอัปเดตอิมเมจแอป | ตั้งแต่ v3.2.1 มีการตรวจสอบรายวันที่ตั้งค่าได้ต่อกลุ่มเครื่อง ต่อเครื่อง หรือต่อแอป: ปิด แจ้งเตือนเท่านั้น หรืออัปเดตอัตโนมัติ การติดตั้งใหม่เริ่มต้นที่อัปเดตอัตโนมัติ การติดตั้งที่อัปเกรดแล้วเริ่มต้นที่ปิด อิมเมจที่ปักหมุดด้วย digest จะถูกข้าม คอนเทนเนอร์ใหม่ที่ล้มเหลวภายใน 2 นาทีจะถูกแทนที่ด้วยคอนเทนเนอร์เดิม และจะได้รับแจ้งหากคอนเทนเนอร์เดิมเริ่มทำงานไม่ได้ ([การอัปเดตอิมเมจ](image-updates.md), [โค้ด][cp-image-updates]) | Watchtower ([เทมเพลต][m4b-watchtower]) | Watchtower ทุก 4 ชั่วโมง ([compose][igm-watchtower]) | Watchtower วันละครั้ง หากเปิดใช้ ([สคริปต์][ii-watchtower]) | Watchtower สองตัว แต่ละตัวจำกัดไว้กับแอปเดียว คือ PacketStream ([compose][cf-watchtower-ps]) และ EarnFM ([compose][cf-watchtower-efm]) แอปอีก 9 ตัวไม่ได้รับการอัปเดต | การอัปเดต add-on ของ Home Assistant |
| การแยก LAN | เปิดเป็นค่าเริ่มต้นสำหรับการติดตั้งใหม่บน Docker แต่ไม่ใช่บน Podman ([การแยก](isolation.md#lan-isolation-by-default), [หมายเหตุ](#cashpilot-notes)) | subnet ของ bridge ของตัวเอง ([การกำหนดค่า][m4b-subnet]) ซึ่งไม่ได้กั้น LAN | IGM Guard เปิดเป็นค่าเริ่มต้นสำหรับการติดตั้งใหม่ตั้งแต่ 3.0.0-beta.10 ตารางไฟร์วอลล์ทิ้งช่วง IP ส่วนตัว ช่วงของ tailnet, link-local metadata และทราฟฟิกไปยังโฮสต์ ([โค้ด][igm-guard]) การติดตั้งที่รันแอปของ IGM อยู่แล้วจะยังปิดอยู่จนกว่าจะเปิดเอง ([โค้ด][igm-guard-mode], [บันทึกประจำรุ่น][igm-release]) | ไม่พบ | ไม่พบ | ไม่พบ |
| ARM | UI และเวิร์กเกอร์สำหรับ arm64 พร้อมการตรวจสอบแพลตฟอร์มก่อนการติดตั้งใช้งานแต่ละครั้ง ([ARM](arm.md)) | ไบนารี arm64 และ armv7 ([รุ่น][m4b-release]) | README อ้างว่ารองรับ amd64 และ arm64, arm32 แบบมีข้อจำกัด และตั้งค่า QEMU ให้ ([README][igm-arch]) | ต้องใช้การจำลอง binfmt สำหรับอิมเมจที่มีเฉพาะ amd64 ([README][ii-arm]) | README ระบุว่าใช้กับ Raspberry Pi ไม่ได้ ([README][cf-raspberry]) | แยกตาม add-on ProxyRack มีเฉพาะ amd64 ([การกำหนดค่า][ha-proxyrack]) |
| UI | เว็บ UI รวมถึงไคลเอนต์ Desktop, Android, MCP และ Home Assistant | CLI เมนู และแดชบอร์ดเว็บในเครื่องที่ผูกกับ 127.0.0.1 เป็นค่าเริ่มต้น ([โค้ด][m4b-bind]) | CLI เมนู และตาม README มีเว็บ UI บนพอร์ต 4747 ที่เข้าถึงได้จาก LAN ([README][igm-webui]) | ไม่มี เป็นสคริปต์ | หน้าบุ๊กมาร์กบนพอร์ต 80 รวมถึง Portainer ([README][cf-ui]) | แผง add-on ของ Home Assistant |
| รุ่นล่าสุด | v3.6.0, 2026-12-08 | 5.1.2, 2026-11-20 หน้านี้เปรียบเทียบ 5.0.0 | 3.0.0-beta.10, 2026-12-04 | ไม่มีรุ่นที่มีเวอร์ชัน | v1.10, 2024-07-17 | 2.0.10, 2026-11-17 หน้านี้เปรียบเทียบ 2.0.6 |
| การเรียกออกภายนอกนอกเหนือจากแอป | การตรวจหาอัปเดต การค้นหา IP สาธารณะ อัตราแลกเปลี่ยน และยอดคงเหลือบนเชน ([หมายเหตุ](#cashpilot-notes)) | GitHub releases สำหรับการตรวจหาอัปเดต ([โค้ด][m4b-updater]) Docker Hub และ ghcr.io เพื่อตรวจสอบแท็กอิมเมจ ([โค้ด][m4b-registry]) เมื่อรันการตรวจสอบ IP จะใช้ `api.ipify.org`, `ifconfig.me` หรือ `icanhazip.com` เพื่อหา IP สาธารณะ และ `ip-api.com` ผ่าน HTTP ธรรมดาเพื่อหาคะแนน IP ([โค้ด][m4b-ipscore]) | GitHub releases ([โค้ด][igm-version]) `api.ipify.org`, `ifconfig.me` หรือ `icanhazip.com` เพื่อหา IP สาธารณะ ([โค้ด][igm-ifconfig]) `ip-api.com` ผ่าน HTTP ธรรมดาเพื่อหาคะแนน IP ([โค้ด][igm-ipscore]) ไม่ได้ตรวจสอบไบนารีปิด | ไม่พบ | ไม่พบ | ไม่พบ |

### หมายเหตุเกี่ยวกับคอลัมน์ของ CashPilotClub { #cashpilot-notes }

- **หลายพร็อกซีหรือหลาย IP** ตั้งแต่ v1.69.0 CashPilotClub รันสำเนาเพิ่มของบริการที่ติดตั้งใช้งานบนเวิร์กเกอร์อยู่แล้ว แต่ละสำเนาผ่านพร็อกซีของตัวเอง SOCKS5 และ HTTP CONNECT ส่งได้เฉพาะ TCP: ทันเนลปล่อยออกเฉพาะ TCP ไปยังพอร์ตของพร็อกซี การ relay UDP ของ SOCKS5 จึงถูกทิ้ง ส่วน Tailscale exit node ส่ง UDP ได้ด้วย แอปหารายได้ใช้ network namespace ร่วมกับคอนเทนเนอร์ทันเนล ([โค้ด][cp-proxy-deploy]) namespace นั้นปล่อยออกเฉพาะ loopback ทันเนล และการเชื่อมต่อของทันเนลเองไปยังพร็อกซี: TCP ไปยังที่อยู่และพอร์ตของพร็อกซี หรือแพ็กเก็ตที่ tailscaled ทำเครื่องหมายไว้ ([ไฟร์วอลล์ของทันเนล][cp-tunnel-fw]) ตั้งแต่ v3.2.1 สำเนาที่มี `NET_ADMIN`, `NET_RAW` หรือ `/dev/net/tun` จะได้ namespace ของตัวเองบนเครือข่ายภายใน ซึ่งมีทางออกเพียงทางเดียวคือเกต (gate) เกตนี้ใช้กฎเหล่านั้นใน namespace ของตัวเอง พ้นจากการเข้าถึงของสำเนา ([ทันเนลแบบแยก](proxies.md#copies-that-need-net_admin-or-net_raw)) พร็อกซีที่ใช้งานไม่ได้จึงหยุดแอปหารายได้ แทนที่จะปล่อยให้ทราฟฟิกรั่วออกไป ([วิธีการทำงาน](proxies.md#how-it-works)) บริการจะรันผ่านพร็อกซีไม่ได้เมื่อต้องใช้ host networking พอร์ตที่เผยแพร่ GPU อุปกรณ์ของโฮสต์อื่นที่ไม่ใช่ `/dev/net/tun` หรือ `SYS_ADMIN` หรือเมื่อข้อกำหนดของบริการห้ามใช้พร็อกซีหรือคอนเทนเนอร์ นอกจากนี้สำเนายังใช้โฟลเดอร์ของโฮสต์ร่วมกับต้นฉบับไม่ได้ ตั้งแต่ v3.2.1 `NET_ADMIN`, `NET_RAW` และ `/dev/net/tun` จะรันได้หลังจากเจ้าของติ๊กยืนยันทีละรายการ ก่อนหน้านี้แต่ละรายการถูกปฏิเสธ บริการที่ข้อกำหนดอาจระงับบัญชีได้ (Honeygain) เคยรันได้ และตอนนี้ต้องติ๊กยืนยันด้วยเช่นกัน ดังนั้นตั้งแต่ v3.2.1 แอปหารายได้ <!-- n:noproxy -->15<!-- /n --> จาก <!-- n:docker -->31<!-- /n --> แอปจึงหารายได้จาก IP ของเซิร์ฟเวอร์เองเท่านั้น ([สิ่งที่รันไม่ได้](proxies.md#what-cannot-run-through-a-proxy))
- **รายได้** ตัวเก็บข้อมูลบางตัวต้องใช้คุกกี้หรือโทเค็นที่คัดลอกจากเบราว์เซอร์ และบางรายการหมดอายุ คู่มือของแต่ละบริการระบุว่าตัวใด
- **ข้อมูลรับรองขณะจัดเก็บ** โดยค่าเริ่มต้น UI เก็บไฟล์คีย์เข้ารหัสไว้ใน data volume เดียวกับฐานข้อมูล ([โค้ด][cp-fernet]) ตั้งแต่ v3.1.0 `CASHPILOT_ENCRYPTION_KEY_FILE` ย้ายคีย์ออกจาก volume นั้นได้ เช่น ไปไว้ใน Docker secret หรือตัวจัดการความลับ (secret manager) จากนั้น UI จะไม่ยอมเริ่มทำงานหากคีย์ถอดรหัสข้อมูลรับรองที่จัดเก็บไว้ไม่ได้เลยสักรายการ ([คู่มือ](encryption-key.md)) ข้อมูลรับรองของแอปหารายได้ไปถึงเวิร์กเกอร์แต่ละตัวเป็นตัวแปรสภาพแวดล้อมของคอนเทนเนอร์ ดังนั้นโดยค่าเริ่มต้นจึงเป็นข้อความธรรมดาในการกำหนดค่า Docker ของเวิร์กเกอร์นั้น (`docker inspect`) ตั้งแต่ v3.1.0 เมื่อตั้ง `CASHPILOT_EARNER_SECRETS=file` เวิร์กเกอร์จะเก็บรหัสผ่านของแอปหารายได้ส่วนใหญ่ในแคตตาล็อกไว้นอกการกำหนดค่านั้น ([คู่มือ](earner-secrets.md))
- **การตั้งค่าคอนเทนเนอร์ของแอปหารายได้** เวิร์กเกอร์ตัด capability ทั้งหมดออก แล้วเพิ่มกลับเฉพาะที่แคตตาล็อกระบุไว้สำหรับบริการนั้น ตั้งค่า `no-new-privileges` และจำกัดจำนวน pids และปฏิเสธคอนเทนเนอร์แบบ privileged ([โค้ด][cp-hardening], [โค้ด][cp-privileged], [ค่าเริ่มต้นด้านความปลอดภัย](security-defaults.md)) Mysterium รันใน network namespace ของตัวเองบน bridge ที่มีรั้วกั้น พร้อม `NET_ADMIN`, `SETUID` และ `SETGID` บนอิมเมจที่ปักหมุดด้วย digest ([แคตตาล็อก][cp-myst]) รันไทม์ gVisor ที่เลือกใช้ได้สามารถเพิ่มเคอร์เนลที่ทำงานใน user space ได้ ([รันไทม์](security-defaults.md#container-runtimes-gvisor-where-it-works))
- **Docker socket** ตั้งแต่ v1.71.0 เวิร์กเกอร์ไม่มี socket socket proxy เป็นผู้ถือ socket นั้น: `drumsergio/cashpilot-socket-proxy` ที่มีนโยบายของ sockguard ฝังอยู่ในอิมเมจ ([compose][cp-sock]) การกรองของ proxy คือตัวควบคุม ส่วนการเมานต์แบบ `:ro` ไม่ใช่ เพราะการ bind Unix socket แบบอ่านอย่างเดียวยังคงเปิดให้ใช้ Docker API ได้เต็มรูปแบบ เวิร์กเกอร์ได้สำเนาที่กรองแล้ว ซึ่งปฏิเสธคอนเทนเนอร์แบบ privileged การ bind `/` หรือ socket และ capability หรืออุปกรณ์ที่อยู่นอกแคตตาล็อก ([socket proxy](security-defaults.md#docker-socket-proxy)) แอปหารายได้ไม่เคยได้รับ socket ([โค้ด][cp-mounts]) ตั้งแต่ sockguard 2.4.10 พร็อกซีจะ bind พาธของโฮสต์ที่อยู่ในรายการเฉพาะตามพาธนั้นเองเท่านั้น symlink ที่ฝังไว้ในโฟลเดอร์ที่อนุญาตจึงไม่พาไปที่ใดเลย และตั้งแต่ v4.0.2 `cashpilot-socket-proxy` ปฏิเสธพาธที่ซ้อนกันใน `CASHPILOT_PROXY_BIND_MOUNTS` และ `CASHPILOT_COMPOSE_DIR` เมื่อเริ่มทำงาน ([รายละเอียด](security-defaults.md#docker-socket-proxy)) รายการบน TrueNAS และ Cosmos และเวิร์กเกอร์บน Unraid ที่ติดตั้งก่อนมีเทมเพลตที่ใช้ socket proxy ยังเมานต์ socket ดิบเข้าเวิร์กเกอร์ ([ร้านแอป](app-stores.md))
- **การแยก LAN** เปิดเป็นค่าเริ่มต้นตั้งแต่ v1.70.0 สำหรับการติดตั้งใหม่ และสำหรับการติดตั้งที่อัปเกรดแล้วซึ่งไม่มีแอปหารายได้อยู่บน bridge เริ่มต้นของ Docker เวิร์กเกอร์วางแอปหารายได้ไว้บน bridge ของตัวเอง และเขียนตารางไฟร์วอลล์สำหรับ bridge นั้น ([โค้ด][cp-fence]) ตารางนี้ทิ้งช่วง IP ส่วนตัว ช่วงของ tailnet, cloud metadata, subnet ที่เชื่อมต่อกับโฮสต์ และตัวโฮสต์เอง เมื่อเปิดการตรวจหา IP สาธารณะไว้ ตารางนี้จะทิ้ง IP สาธารณะของบ้านด้วย ([การแยก](isolation.md#lan-isolation-by-default)) การติดตั้งที่อัปเกรดแล้วซึ่งแอปหารายได้อยู่บน bridge เริ่มต้นอยู่แล้วจะยังอยู่ที่นั่นจนกว่าจะกด **Turn on isolation** (เปิดการแยก) `CASHPILOT_ISOLATION=off` ปิดการแยก เมื่อตั้งค่า `CASHPILOT_CONTAINER_NETWORK` ไว้ CashPilotClub จะไม่เขียนรั้วกั้นให้เครือข่ายนั้น และกฎไฟร์วอลล์เป็นหน้าที่ของคุณ บน Podman ไม่มีรั้วกั้น และหน้ากลุ่มเครื่องจะแจ้งไว้ ([โหมด](isolation.md#modes), [โค้ด][cp-fence-mode]) ตั้งแต่ 2.0.7 Mysterium ก็มีรั้วกั้นด้วย โหนดที่ติดตั้งใช้งานด้วย 2.0.6 หรือก่อนหน้าจะอยู่บนเครือข่ายของโฮสต์จนกว่าจะติดตั้งใช้งานใหม่ ([Mysterium หลังรั้วกั้น](mysterium-fence.md)) มีการตรวจสอบที่แสดงว่าแอปหารายได้เข้าถึงอะไรได้บ้าง ([การตรวจสอบ](isolation-check.md))
- **การเรียกออกภายนอก** นอกจากตัวแอปเองแล้ว CashPilotClub เรียกไปยัง:
    - GitHub releases วันละครั้ง เพื่อตรวจหาอัปเดต (`CASHPILOT_UPDATE_CHECK=off` หยุดได้, [โค้ด][cp-update])
    - `api.ipify.org`, `ifconfig.me` หรือ `icanhazip.com` ชั่วโมงละครั้งจากแต่ละเวิร์กเกอร์ เพื่อหา IP สาธารณะ (`CASHPILOT_EGRESS_DETECT=off` หยุดได้, [โค้ด][cp-egress])
    - CoinGecko และ Frankfurter สำหรับอัตราแลกเปลี่ยน ([โค้ด][cp-rates])
    - mempool.space, api.kaspa.org และโหนด RPC สาธารณะของ Ethereum, Ethereum Classic, Polygon และ Solana สำหรับ [ยอดคงเหลือบนเชน](onchain.md)
    - iptoasn.com สำหรับตารางชื่อเครือข่ายของ CashPilotClub อย่างมากสัปดาห์ละครั้ง ขณะที่มีเวิร์กเกอร์เปิด [กิจกรรม](activity.md#network-names-and-countries) ไว้ หรือการตรวจสอบ IP ไม่ได้ปิดอยู่ ([โค้ด][cp-ipgeo])
    - GitHub (raw.githubusercontent.com), check.torproject.org และ spamhaus.org สำหรับรายการของ [คุณภาพ IP](ip-quality.md) อย่างมากวันละครั้ง (รายการ Tor ทุก 6 ชั่วโมง) ไม่มีการส่ง IP ขาออกใด ๆ หยุดได้ที่ Settings → IP checks → Off (การตั้งค่า → การตรวจสอบ IP → ปิด)
    - proxycheck.io, api.ipapi.is และ api.abuseipdb.com เฉพาะเมื่อเจ้าของตั้งการตรวจสอบ IP เป็นแบบออนไลน์ แต่ละแห่งจะได้รับ IP ขาออกที่ตรวจสอบ ([คุณภาพ IP](ip-quality.md#the-online-services))
    - ผู้ให้บริการแต่ละราย สำหรับตัวเก็บข้อมูล

    แดชบอร์ดให้บริการฟอนต์และ Chart.js ด้วยตัวเอง การเปิดดูหน้าจึงไม่เรียก CDN ใดเลย

ไม่มีโปรเจกต์ใดส่งข้อมูลการใช้งาน (telemetry) ในโค้ดที่เราอ่าน ส่วนไบนารีปิดของ IGM อ่านไม่ได้

ทุกโปรเจกต์ในที่นี้ส่งข้อมูลรับรองของแอปให้คอนเทนเนอร์เป็นตัวแปรสภาพแวดล้อม และ InternetIncome ส่งบางรายการเป็นอาร์กิวเมนต์ของคำสั่งด้วย ดังนั้นบนโฮสต์ที่รันแอป ข้อมูลเหล่านี้จึงเป็นข้อความธรรมดาในการกำหนดค่าคอนเทนเนอร์ของ Docker (`Env` และ `Args` ใน `docker inspect`) ซึ่งใครก็ตามที่เข้าถึง Docker ได้ก็อ่านได้ ตั้งแต่ v3.1.0 CashPilotClub สามารถเลือกเก็บรหัสผ่านของแอปหารายได้ส่วนใหญ่ในแคตตาล็อกไว้นอกการกำหนดค่านี้ได้ (ดูหมายเหตุของ CashPilotClub) แถว "ข้อมูลรับรองขณะจัดเก็บ" อธิบายเฉพาะสำเนาที่จัดเก็บไว้เท่านั้น

## วิธีที่เรานับ { #how-we-counted }

- **CashPilotClub** บริการในแคตตาล็อกที่มีสถานะ active หรือ beta และมีอิมเมจ Docker ไม่นับการประมวลผลด้วย GPU หรือพูลการขุด ตัวเลขในหน้านี้มาจาก `cashpilot-tools-catalog generate-readme-tables` และ CI จะล้มเหลวหากคลาดเคลื่อน
- **money4band 5.0.0** ไฟล์ JSON หนึ่งไฟล์ต่อแอปใน `config/catalog/supported/`: 15 "35 apps" ใน README นับแคตตาล็อกของชุมชนซึ่งปิดไว้เป็นค่าเริ่มต้นด้วย ([การกำหนดค่า][m4b-community]) รวมถึงแอปที่ไม่มีอิมเมจ Docker และแอปที่เลิกใช้แล้ว
- **IGM** รายการใน `apps.json`: 20 เปิดใช้ทั้งหมด ไม่นับคอนเทนเนอร์พร็อกซี Watchtower และ sidecar สำหรับเคลม
- **InternetIncome** บล็อกความคิดเห็น `# Starting ... container` แต่ละบล็อกใน `internetIncome.sh` ยกเว้นบล็อกพร็อกซีและ Watchtower: 26 บล็อก Chrome และ Firefox ของ Ebesucher นับเป็นแอปเดียว EarnFM และ EarnFM Fleetshare ซึ่งใช้บัญชี EarnFM เดียวกันก็นับเป็นแอปเดียวเช่นกัน บล็อกส่วนขยาย Depin เริ่ม Grass และ Gradient ([สคริปต์][ii-depin]) ซึ่งเป็นสองแอป รวม 25 ตารางใน README แสดง 30 แอป บางแอปมีเพียงลิงก์สมัคร
- **CashFactory** บริการหารายได้ใน `docker-compose.yml`: 11 ไม่นับ Portainer เว็บเซิร์ฟเวอร์ และ Watchtower สองตัว มีบริการหนึ่งที่ถูกคอมเมนต์ไว้
- **HA add-ons** โฟลเดอร์ add-on ที่มีไฟล์การกำหนดค่า: 10 เก้าโฟลเดอร์ใช้ `config.yaml` และ EarnFM ใช้ `config.yml` ([EarnFM][ha-earnfm])
- **ผู้ให้บริการที่เลิกให้บริการแล้ว** ผู้ให้บริการนับว่าเลิกให้บริการแล้วเมื่อหน้า [บริการที่ยุติแล้ว](discontinued-services.md) ของเราระบุไว้เช่นนั้น Pawns ก็นับด้วย: หน้าของ Pawns เองระบุว่าไม่ได้ให้บริการแชร์แบนด์วิดท์อีกต่อไป ([Pawns][pawns-end]) เราตรวจสอบแต่ละรายการเมื่อวันที่ 2026-12-09

เราไม่ได้ตรวจสอบว่าแต่ละแอปในแต่ละรายการยังจ่ายเงินอยู่หรือไม่

[m4b-tree]: https://github.com/MRColorR/money4band/tree/af9d903e1908f5e7fc205ab6871bad2e0ca51f28
[m4b-release]: https://github.com/MRColorR/money4band/releases/tag/5.0.0
[m4b-catalog]: https://github.com/MRColorR/money4band/tree/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/catalog/supported
[m4b-readme-35]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/README.md?plain=1#L114-L116
[m4b-features]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/README.md?plain=1#L98-L102
[m4b-multiproxy]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/network/multiproxy.py
[m4b-earnings]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/apps/earnings.py#L36-L48
[m4b-crypto]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/core/crypto.py#L20-L22
[m4b-nnp]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/docker/compose_builder.py#L459-L462
[m4b-tun]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/template/user-config.json#L54-L67
[m4b-watchtower]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/template/user-config.json#L78-L97
[m4b-image]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/catalog/supported/HONEYGAIN.json
[m4b-subnet]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/m4b-config.json#L362
[m4b-community]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/m4b-config.json#L375-L381
[m4b-bind]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/api/server.py#L613-L624
[m4b-updater]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/updater.py#L165-L168
[m4b-registry]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/docker/checker.py#L15-L16
[m4b-ipscore]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/network/ip_scorer.py#L24-L30
[m4b-512-pawns]: https://github.com/MRColorR/money4band/blob/eebbdd410131e4b0fd4c9f9d49f84dc60e6a0e3d/config/catalog/supported/IPROYALPAWNS.json

[igm-tree]: https://github.com/XternA/income-generator/tree/79f019398b3c5aceecd9a4c00431a21986f7a7e5
[igm-license]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/LICENSE
[igm-apps]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/apps.json
[igm-features]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L28-L37
[igm-install]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L49
[igm-webui]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L79
[igm-arch]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L126-L132
[igm-installer-sums]: https://github.com/XternA/income-generator/blob/662225aa9ca009a991d1c6247a369ef20adc6850/install.sh#L291-L302
[igm-proxy]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.proxy.yml#L1-L48
[igm-sidecars]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.service.yml
[igm-hosting]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml
[igm-hosting-myst]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml#L105-L116
[igm-watchtower]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.yml#L1-L40
[igm-encryptor]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/encryptor.sh#L15-L22
[igm-version]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/core/version.sh#L8
[igm-ifconfig]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/core/network.sh#L8-L15
[igm-release]: https://github.com/XternA/income-generator/releases/tag/3.0.0-beta.10
[igm-sockguard]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.yml#L41-L73
[igm-watchtower-raw]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.watchtower-raw.yml
[igm-guard]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L149-L185
[igm-guard-mode]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L289-L307
[igm-guard-switch]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L404-L410
[igm-bearshare]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml#L186-L198
[igm-packetshare]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.single.yml#L57-L70
[igm-ipscore]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/ip/ip-score.sh#L94-L97

[ii-tree]: https://github.com/engageub/InternetIncome/tree/91c33890e8c93899e16f9e6bf82e75d9ff42a89b
[ii-license]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L142-L145
[ii-readme-top]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L1-L6
[ii-arm]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L81-L85
[ii-script]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh
[ii-sock-helper]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L538
[ii-seccomp]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L562
[ii-password-arg]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1056
[ii-depin]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1068-L1080
[ii-pawns]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1007-L1025
[ii-packetshare]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1049-L1067
[ii-p2p]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1120-L1138
[ii-wizardgain]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1194-L1212
[ii-honeygain]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1095-L1100
[ii-watchtower]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1439-L1445

[cf-tree]: https://github.com/OlivierGaland/CashFactory/tree/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94
[cf-license-file]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/LICENSE
[cf-license]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L50-L53
[cf-raspberry]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L61
[cf-ui]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L46-L47
[cf-compose]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml
[cf-portainer]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L28-L36
[cf-watchtower-ps]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L131-L145
[cf-watchtower-efm]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L254-L268
[cf-env]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/.env#L25-L26
[cf-dead]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L83-L115
[cf-setup]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/setup.sh#L12

[ha-tree]: https://github.com/bvlinsky/home-assistant-passive-income/tree/bf4b9f4558a06fef28154cde51d2aff087713b0e
[ha-config]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/honeygain/config.yaml
[ha-proxyrack]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/proxyrack/config.yaml
[ha-dockerfile]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/honeygain/Dockerfile#L1
[ha-bump]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/.github/workflows/update-addon-versions.yml#L5
[ha-pawns]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/pawns/config.yaml
[ha-earnfm]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/earnfm/config.yml
[ha-options]: https://developers.home-assistant.io/docs/add-ons/configuration#options--schema

[cp-payouts]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/database.py#L541-L557
[cp-fernet]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/database.py#L51
[cp-hardening]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/orchestrator.py#L1534-L1541
[cp-privileged]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L1977-L1978
[cp-mounts]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L1586-L1631
[cp-myst]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/services/bandwidth/mysterium.yml#L25-L27
[cp-pin-test]: https://github.com/GeiserX/CashPilot/blob/02664c39a36d04c1555bfda169f478323d6d48e3/tests/test_catalog_image_pins.py#L16-L46
[cp-sock]: https://github.com/GeiserX/CashPilot/blob/4e205e8f02b812ee9dc2d72e4b3f5622f2d4322b/docker-compose.yml#L146-L205
[cp-update]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/update_check.py#L46-L56
[cp-rates]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/exchange_rates.py#L125-L145
[cp-egress]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L373-L380
[cp-proxy-deploy]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/proxy_tunnel.py#L1145
[cp-tunnel-fw]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/tunnel/cp-tunnel#L1-L27
[cp-fence]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/lan_fence.py#L103-L125
[cp-fence-mode]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/lan_fence.py#L29-L52
[cp-ipgeo]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/ipgeo.py#L1-L40
[cp-image-updates]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/image_updates.py#L19-L30
[cp-undeployable]: https://github.com/GeiserX/CashPilot/blob/b9ea4df631f0aa270acd1640784cc184e7370254/app/constants.py#L50-L54
[cp-liveness]: https://github.com/GeiserX/CashPilot/blob/b9ea4df631f0aa270acd1640784cc184e7370254/.github/workflows/catalog-liveness.yml#L1-L10

[pawns-end]: https://pawns.app/llm-info/
