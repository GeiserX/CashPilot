---
source_hash: 0aca8b8904ef
---

# ร้านแอป { #app-stores }

ติดตั้ง CashPilotClub ได้จากร้านแอปของระบบโฮมเซิร์ฟเวอร์หลายระบบ
แพ็กเกจที่มีเวิร์กเกอร์ในเครื่องจะติดตั้งแดชบอร์ด (`drumsergio/cashpilot`) และเวิร์กเกอร์
(`drumsergio/cashpilot-worker`) ซึ่งเริ่มและหยุดคอนเทนเนอร์ของบริการ
เทมเพลต Unraid แอป Umbrel และแพ็กเกจ CasaOS และ Runtipi ก็ติดตั้ง
Docker socket proxy จาก `docker-compose.yml` ด้วย เวิร์กเกอร์ของสิ่งเหล่านี้จึง
ไม่เคยถือ Docker socket ดิบ ส่วนแอป TrueNAS รายการใน Cosmos และ
แพ็กเกจใน pull request ที่เปิดอยู่ของร้านแอป CasaOS ยังคง mount Docker
socket เข้าเวิร์กเกอร์โดยตรง

ไม่ว่าจะใช้ร้านแอปใด ให้เก็บแดชบอร์ดไว้ใน LAN หรือ VPN เท่านั้น แดชบอร์ดสั่งงาน
เวิร์กเกอร์ได้ และเวิร์กเกอร์ควบคุม Docker บนโฮสต์ หากเวิร์กเกอร์ถือ
socket เอง นั่นเท่ากับเป็น root บนโฮสต์

## มีให้ติดตั้งแล้ว { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid ต้องใช้ไลเซนส์ หากคุณยังไม่มี สามารถซื้อได้ผ่าน[ลิงก์แนะนำ](https://unraid.net/pricing?via=b4de8c)ของเรา ลิงก์แนะนำ: CashPilotClub อาจได้รับค่าคอมมิชชัน โดยคุณไม่ต้องจ่ายเพิ่ม

ค้นหา **CashPilot** ในแท็บ Apps แล้วติดตั้งสามเทมเพลต:
`cashpilot` (แดชบอร์ด), `cashpilot-socket-proxy` และ `cashpilot-worker`

1. ติดตั้ง `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`) ซึ่งเป็นคอนเทนเนอร์เดียวที่เมานต์ `/var/run/docker.sock` แบบอ่านอย่างเดียว ไม่มีเครือข่าย และมีนโยบาย sockguard พร้อมไดเจสต์ฝังมาในอิมเมจ
2. ติดตั้ง `cashpilot` แล้วจึงติดตั้ง `cashpilot-worker` ตั้งค่า `CASHPILOT_API_KEY` ให้เหมือนกันทั้งสองตัว เวิร์กเกอร์และพร็อกซีใช้โฟลเดอร์โฮสต์ `/var/run/cashpilot-docker` ร่วมกัน ซึ่งพร็อกซีให้บริการซ็อกเก็ตที่กรองแล้วและเขียน `policy.digest` ไว้ที่นั่น

ในการติดตั้งใหม่ โดยค่าเริ่มต้น เวิร์กเกอร์จะตั้งรั้วกั้นแอปหารายได้ของตนไม่ให้เข้าถึง LAN (**LAN isolation** เป็น
`auto`) ให้ตั้ง **Settings**, **Docker**, **Preserve user defined networks** เป็น
**Yes** มิฉะนั้นแอปหารายได้จะหยุดทำงานหลังรีบูตทุกครั้ง จนกว่าเวิร์กเกอร์จะย้าย
กลับมา

การติดตั้งจากก่อนมี proxy จะยังให้เวิร์กเกอร์ใช้ socket ดิบ เพราะ
Community Applications ไม่เคยเปลี่ยนคอนเทนเนอร์ที่ติดตั้งไว้แล้ว วิธีย้าย:

1. หยุด `cashpilot-worker`
2. ติดป้ายกำกับ (label) สิ่งที่เวิร์กเกอร์ตัวเก่าสร้างไว้ เพื่อให้เวิร์กเกอร์ยังจัดการสิ่งเหล่านั้นได้
   หลัง proxy คำสั่งนี้ทำงานครั้งเดียวด้วย socket ดิบแล้วจบ:

   ตัวอย่างนี้ใช้เวิร์กเกอร์ 3.x สำหรับการย้ายก่อนอัปเกรด
   เวิร์กเกอร์ 4.0 ก็รันการย้ายนี้ได้เช่นกัน โดยคำสั่ง `python -m app.owner_migrate`
   ของเวิร์กเกอร์รุ่นนั้นจะเรียก `cashpilot migrate-owners`

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:3 -m app.owner_migrate
   ```

   คำสั่งนี้เก็บสำเนาของแต่ละ volume ที่ย้ายไว้เป็น `<volume>-pre-isolation`
   ตรวจสอบว่าสำเร็จ: `echo $?` ที่รันทันทีหลังคำสั่งต้องพิมพ์ `0` หาก
   พิมพ์ค่าอื่น ให้อ่านเอาต์พุตของคำสั่ง แก้สาเหตุ แล้วรัน
   คำสั่งเดิมอีกครั้ง แต่ละขั้นตอนถูกบันทึกไว้ในโฟลเดอร์ `cashpilot-migrate`
   การรันซ้ำจึงทำสิ่งที่การรันที่ล้มเหลวเริ่มไว้ต่อจนเสร็จ อย่าติดตั้ง
   proxy จนกว่าคำสั่งจะจบด้วย `0`

   จากนั้นอ่านบรรทัดสุดท้ายของเอาต์พุต *Migration complete* หมายความว่า
   เวิร์กเกอร์จัดการทุกอย่างหลัง proxy ได้ *Migration done, with N
   thing(s) left as they were* หมายความว่าคำสั่งพบบางอย่างที่ย้ายไม่ได้
   เช่น volume หรือเครือข่ายที่คอนเทนเนอร์ซึ่งเวิร์กเกอร์ไม่ได้
   ติดตั้งใช้งานก็ใช้อยู่ด้วย บรรทัดด้านบนจะระบุแต่ละรายการและคำสั่งที่
   ปลดรายการนั้น ให้รันคำสั่งเหล่านั้นและรันการย้ายอีกครั้ง จนกว่าบรรทัดสุดท้าย
   จะเป็น *Migration complete* สิ่งที่ปล่อยไว้ตามเดิมยังทำงานได้ แต่
   เวิร์กเกอร์จะจัดการสิ่งนั้นหลัง proxy ไม่ได้
3. ติดตั้ง `cashpilot-socket-proxy` ตามข้างต้น
4. แก้ไข `cashpilot-worker`: ลบพาธ **Docker Socket** แล้วเพิ่มพาธ **Filtered socket**, `DOCKER_HOST` และพารามิเตอร์เพิ่มเติม `--label cashpilot.deployed-by=worker` จากเทมเพลตปัจจุบัน หรือลบคอนเทนเนอร์แล้วติดตั้งเทมเพลตใหม่โดยใช้โฟลเดอร์ **Data** เดิม ตั้ง **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) เป็นเวอร์ชัน `X.Y.Z` เดียวกับพร็อกซี ตั้ง **Repository** ของแดชบอร์ดเป็น `drumsergio/cashpilot:X.Y.Z`

เทมเพลตที่ https://github.com/GeiserX/CashPilot/tree/main/unraid ปักหมุดแดชบอร์ด ซ็อกเก็ตพร็อกซี และเวิร์กเกอร์ไว้ที่รีลีสที่แน่นอน คอนเทนเนอร์ที่ติดตั้งแล้วจะคงแท็กอิมเมจที่บันทึกไว้ วิธีอัปเกรด:

1. สำรองข้อมูลก่อน ทำตาม[สำรองข้อมูลก่อนเปลี่ยนแปลงสิ่งใด](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#back-up-before-changing-anything) ข้อมูลสำรองอัตโนมัติอยู่บนดิสก์เดียวกับข้อมูล จึงใช้แทนข้อมูลสำรองนี้ไม่ได้ บน Unraid คอนเทนเนอร์แดชบอร์ดชื่อ `cashpilot`: ตรงที่คำสั่งสำรองข้อมูลเขียนว่า `cashpilot-ui` ให้เขียน `cashpilot` ส่วนขั้นตอนที่ใช้ `docker compose stop` ให้หยุดคอนเทนเนอร์ในหน้า **Docker** แทน
2. หยุด `cashpilot-worker`
3. ตั้ง **Repository** ของแดชบอร์ด (`drumsergio/cashpilot:X.Y.Z`) เป็นเวอร์ชันเป้าหมายแล้วคลิก **Apply**
4. แก้ไข `cashpilot-socket-proxy` ตั้ง **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) เป็นเวอร์ชันเป้าหมาย แล้วคลิก **Apply** (หากอัปเกรดจาก 3.x ให้ล้าง **Post Arguments** `serve --config /config/sockguard.yaml` และลบพาธ `/config` **Policy** ที่ไม่ได้ใช้แล้วด้วย ดู `UPGRADING.md`)
5. แก้ไข `cashpilot-worker` ตั้ง **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) เป็นเวอร์ชันเดียวกัน แล้วคลิก **Apply**
6. หากคุณมี worker บนโฮสต์อื่น ขั้นตอนสำรองข้อมูลได้หยุด worker เหล่านั้นด้วย ให้อัปเกรดแล้วเริ่มใหม่อีกครั้ง: [อัปเกรด worker แต่ละตัวและ socket proxy ของมัน](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#upgrade-each-worker-and-its-socket-proxy)

### TrueNAS SCALE { #truenas-scale }

CashPilotClub อยู่ใน train **community** ของ TrueNAS เปิด Apps แล้วไปที่ Discover Apps
และค้นหา **CashPilot**

นิยามแอปดูแลอยู่ที่
[truenas/apps](https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot) และปักหมุด
digest ของอิมเมจที่แน่นอน บอตของ TrueNAS เองจะย้ายไปรุ่นใหม่ จึงอาจ
ตามหลัง CashPilotClub รุ่นล่าสุดอยู่สองสามรุ่น

ปัจจุบันเวิร์กเกอร์ของแอปนี้ mount Docker socket โดยตรง โดยไม่มี socket proxy
แคตตาล็อกของ TrueNAS ปฏิเสธการเพิ่ม proxy สำหรับแอปนี้เพียงแอปเดียว
([truenas/apps#6861](https://github.com/truenas/apps/pull/6861)) เพราะต้องการ socket proxy แบบเดียว
สำหรับทุกแอปในแคตตาล็อกที่ใช้ Docker socket ระหว่างที่ยังไม่มีสิ่งนั้น
ให้ติดตั้งด้วย Docker Compose หากต้องการ proxy
([เริ่มต้นใช้งาน](getting-started.md))

### Cosmos { #cosmos }

CashPilotClub อยู่ในตลาด ServApps ของ Cosmos ในชื่อ **CashPilot**
รายการนี้อยู่ในที่เก็บโค้ดของตลาดเอง ที่
[cosmos-servapps-official](https://github.com/azukaar/cosmos-servapps-official/tree/master/servapps/CashPilot)
และปัจจุบันยังตามหลังการติดตั้งแบบอื่นของเรา:

- ใช้ `drumsergio/cashpilot:latest` และ `drumsergio/cashpilot-worker:latest`
  การติดตั้งจึงได้บิลด์ใดก็ตามที่แท็กเหล่านั้นชี้ไปในขณะนั้น
- mount `/var/run/docker.sock` เข้าเวิร์กเกอร์โดยตรง โดยไม่มี socket
  proxy ในกรณีนี้เวิร์กเกอร์มีสิทธิ์ root บนโฮสต์

pull request ที่เพิ่ม socket proxy และปักหมุดแท็กอิมเมจกำลังรอ
การตรวจสอบ ([cosmos-servapps-official#357](https://github.com/azukaar/cosmos-servapps-official/pull/357))
ระหว่างที่ยังไม่ถูก merge ให้ติดตั้งด้วย Docker Compose
แทน ([เริ่มต้นใช้งาน](getting-started.md))

### Umbrel { #umbrel }

เพิ่มร้านแอปชุมชน GeiserX ใน umbrelOS: เปิด App Store คลิก
เมนู **⋯** เลือก **Community App Stores** แล้ววาง
https://github.com/GeiserX/umbrel-app-store

จากนั้นติดตั้ง CashPilotClub จากร้านนั้น ซึ่งจะติดตั้งแดชบอร์ด Docker
socket proxy และเวิร์กเกอร์ชื่อ `umbrel` จึงติดตั้งใช้งานแอปหารายได้บน
เครื่อง Umbrel เองได้ มีเพียง proxy ที่ mount Docker socket ของ umbrelOS แบบอ่านอย่างเดียว และ
แอปหารายได้ถูกรั้วกั้นไม่ให้เข้าถึง LAN และเครื่อง Umbrel โดย Umbrel จะอัปเดต
เวิร์กเกอร์พร้อมกับแอป เวิร์กเกอร์บนเครื่องอื่นเข้าร่วมได้จาก
หน้ากลุ่มเครื่อง

เมื่อเปิดครั้งแรก ให้ใช้รหัสผ่านที่ Umbrel แสดงเป็นโทเค็นตั้งค่า CashPilotClub
แล้วเลือกรหัสผ่านเจ้าของ CashPilotClub ของคุณเอง

ก่อนถอนการติดตั้งแอป ให้ลบแอปหารายได้แต่ละตัวออกจากแดชบอร์ด
umbrelOS ถอนการติดตั้งแอปโดยไม่มีขั้นตอนที่จะลบแอปหารายได้ได้
แอปเหล่านั้นจึงจะทำงานต่อไปโดยไม่มีเวิร์กเกอร์ที่คอยรักษารั้วกั้นไว้
[การลบ CashPilotClub ทั้งหมด](uninstall.md#umbrel) จะลบตัวที่ยังเหลืออยู่

## รอการตรวจสอบ { #waiting-for-review }

### CasaOS { #casaos }

มี pull request ที่เปิดอยู่ในร้านแอป CasaOS:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

ระหว่างที่ยังไม่ถูก merge ให้ติดตั้งเป็นแอปแบบกำหนดเอง: ใน CasaOS เลือก App Store
แล้ว Custom Install แล้ว Import และวางเนื้อหาของ
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

ต้องใช้ CasaOS 0.4.5 ขึ้นไป

ไฟล์นี้ปักหมุดแดชบอร์ด socket proxy และเวิร์กเกอร์ไว้ที่รุ่นที่แน่นอน
รุ่นเดียวกัน ให้คงแท็กทั้งสามไว้ให้ตรงกัน อิมเมจของ proxy มีนโยบาย
สำหรับเวิร์กเกอร์รุ่นนั้นรวมอยู่แล้ว

## เตรียมไว้แล้ว ยังไม่ได้ส่ง { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

แพ็กเกจพร้อมแล้วใน
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
แต่ยังไม่อยู่ในร้านแอป Runtipi หากต้องการใช้ตอนนี้ ให้เพิ่มร้านแอป GeiserX
ใน Runtipi ที่ **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

แอป CashPilotClub ในร้านนั้นติดตั้ง socket proxy ตัวเดียวกัน และคงชื่อ service
และโฟลเดอร์ข้อมูลของเวอร์ชันเก่าไว้ การอัปเดตจึงแทนที่ของเดิมในที่เดิม

## ระบบอื่น { #other-systems }

สำหรับระบบอื่น ให้ใช้ `docker-compose.yml` จากที่เก็บโค้ด ตามที่อธิบายใน
[เริ่มต้นใช้งาน](getting-started.md)
