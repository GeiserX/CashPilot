---
source_hash: 07950ab5fb39
---

# ร้านแอป { #app-stores }

ติดตั้ง CashPilot ได้จากร้านแอปของระบบโฮมเซิร์ฟเวอร์หลายระบบ
แพ็กเกจที่มี worker ในเครื่องจะติดตั้งแดชบอร์ด (`drumsergio/cashpilot`) และเวิร์กเกอร์
(`drumsergio/cashpilot-worker`) ซึ่งเริ่มและหยุดคอนเทนเนอร์ของบริการ
เทมเพลต Unraid และแพ็กเกจ CasaOS และ Runtipi ก็ติดตั้ง
Docker socket proxy จาก `docker-compose.yml` ด้วย เวิร์กเกอร์ของสิ่งเหล่านี้จึง
ไม่เคยถือ Docker socket ดิบ ส่วนแอป TrueNAS และ
แพ็กเกจใน pull request ที่เปิดอยู่ของร้านแอป CasaOS ยังคง mount Docker
socket เข้าเวิร์กเกอร์โดยตรง

ไม่ว่าจะใช้ร้านแอปใด ให้เก็บแดชบอร์ดไว้ใน LAN หรือ VPN เท่านั้น แดชบอร์ดสั่งงาน
เวิร์กเกอร์ได้ และเวิร์กเกอร์ควบคุม Docker บนโฮสต์ หากเวิร์กเกอร์ถือ
socket เอง นั่นเท่ากับเป็น root บนโฮสต์

## มีให้ติดตั้งแล้ว { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid ต้องใช้ไลเซนส์ หากคุณยังไม่มี สามารถซื้อได้ผ่าน[ลิงก์แนะนำ](https://unraid.net/pricing?via=b4de8c)ของเรา ลิงก์แนะนำ: CashPilotClub ได้รับ 10% ของราคาไลเซนส์ โดยไม่มีค่าใช้จ่ายเพิ่มสำหรับคุณ

ค้นหา **CashPilot** ในแท็บ Apps แล้วติดตั้งสามเทมเพลต:
`cashpilot` (แดชบอร์ด), `cashpilot-socket-proxy` และ `cashpilot-worker`

ให้คงโฟลเดอร์ **Policy** ของ proxy ไว้ที่ค่าเริ่มต้น
`/mnt/user/appdata/cashpilot-socket-proxy` คำสั่งด้านล่าง ภาพรวม (overview) ของเทมเพลต
และขั้นตอนอัปเดตของเวิร์กเกอร์ล้วนใช้โฟลเดอร์นั้น หากใช้โฟลเดอร์อื่น
proxy จะไม่พบนโยบายและจะไม่ให้บริการ socket เลย

1. เขียนนโยบายของ proxy จากเทอร์มินัลของ Unraid คำสั่งอยู่ในภาพรวมของเทมเพลต
   `cashpilot-socket-proxy` คำสั่งนี้เขียน
   `/mnt/user/appdata/cashpilot-socket-proxy/sockguard.yaml.new` จาก
   อิมเมจของเวิร์กเกอร์ และพิมพ์ค่า fingerprint ของนโยบายออกมา หากคำสั่งล้มเหลว
   ให้หยุดที่นี่ เมื่อคำสั่งสำเร็จแล้ว ให้ย้ายไฟล์เข้าที่

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```
2. ติดตั้ง `cashpilot-socket-proxy` นี่เป็นคอนเทนเนอร์เดียวที่ mount
   `/var/run/docker.sock` แบบอ่านอย่างเดียว และไม่มีเครือข่าย
3. ติดตั้ง `cashpilot` แล้วจึงติดตั้ง `cashpilot-worker` ตั้งค่า
   `CASHPILOT_API_KEY` เดียวกันทั้งสองตัว และใส่ค่า fingerprint ลงใน
   **Proxy policy fingerprint** ของเวิร์กเกอร์ เวิร์กเกอร์และ proxy ใช้โฟลเดอร์
   `/var/run/cashpilot-docker` บนโฮสต์ร่วมกัน ซึ่งเป็นที่ที่ proxy ให้บริการ
   socket ที่กรองแล้ว

โดยค่าเริ่มต้น เวิร์กเกอร์จะตั้งรั้วกั้นแอปหารายได้ของตนไม่ให้เข้าถึง LAN (**LAN isolation** เป็น
`auto`) ให้ตั้ง **Settings**, **Docker**, **Preserve user defined networks** เป็น
**Yes** มิฉะนั้นแอปหารายได้จะหยุดทำงานหลังรีบูตทุกครั้ง จนกว่าเวิร์กเกอร์จะย้าย
กลับมา

การติดตั้งจากก่อนมี proxy จะยังให้เวิร์กเกอร์ใช้ socket ดิบ เพราะ
Community Applications ไม่เคยเปลี่ยนคอนเทนเนอร์ที่ติดตั้งไว้แล้ว วิธีย้าย:

1. หยุด `cashpilot-worker`
2. ติดป้ายกำกับ (label) สิ่งที่เวิร์กเกอร์ตัวเก่าสร้างไว้ เพื่อให้เวิร์กเกอร์ยังจัดการสิ่งเหล่านั้นได้
   หลัง proxy คำสั่งนี้ทำงานครั้งเดียวด้วย socket ดิบแล้วจบ:

   แทนที่ `X.Y.Z` ด้วยเวอร์ชันที่แสดงในเทมเพลต worker ปัจจุบัน

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:X.Y.Z -m app.owner_migrate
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
4. แก้ไข `cashpilot-worker`: ลบพาธ **Docker Socket** และเพิ่มพาธ
   **Filtered socket**, `DOCKER_HOST`, ค่า fingerprint และพารามิเตอร์เพิ่มเติม
   `--label cashpilot.deployed-by=worker` จากเทมเพลต
   ปัจจุบัน หรือลบคอนเทนเนอร์แล้วติดตั้งเทมเพลตใหม่โดยใช้
   โฟลเดอร์ **Data** เดิม
   ตั้งค่า **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) ให้เป็นเวอร์ชัน `X.Y.Z` เดียวกับที่ใช้สร้างนโยบาย
   ตั้งค่า **Repository** ของแดชบอร์ดเป็น `drumsergio/cashpilot:X.Y.Z`

เทมเพลตใน https://github.com/GeiserX/CashPilot/tree/main/unraid ระบุรุ่นที่แน่นอนของแดชบอร์ดและ worker คอนเทนเนอร์ที่ติดตั้งแล้วจะเก็บแท็กอิมเมจเดิมไว้ หากต้องการอัปเกรด ให้หยุด worker ก่อน แล้วนำคำสั่งนโยบายสำหรับเวอร์ชันเป้าหมายมาจากเทมเพลตพร็อกซีปัจจุบัน

1. รันคำสั่งนโยบายอีกครั้ง คำสั่งจะลบไฟล์ตัวเลือกจากการรันครั้งก่อน
   ก่อนเขียนไฟล์ใหม่ หากคำสั่งล้มเหลว ให้หยุดที่นี่
2. เปรียบเทียบสองไฟล์และอ่านว่ามีอะไรเปลี่ยน:

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && diff 'sockguard.yaml' 'sockguard.yaml.new'
   ```

3. หลังตรวจดู diff แล้ว ให้รันคำสั่งนี้แยกต่างหากเพื่อย้ายไฟล์ใหม่
   เข้าที่

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```

   หลังจากเปิดใช้นโยบายแล้ว ให้รีสตาร์ต `cashpilot-socket-proxy` แก้ไข worker ครั้งเดียวโดยตั้ง **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) เป็นเวอร์ชันเป้าหมาย และตั้ง **Proxy policy fingerprint** เป็นลายนิ้วมือใหม่ จากนั้นตั้ง **Repository** (`drumsergio/cashpilot:X.Y.Z`) ของแดชบอร์ดเป็นเวอร์ชันเดียวกัน

### TrueNAS SCALE { #truenas-scale }

CashPilot อยู่ใน train **community** ของ TrueNAS เปิด Apps แล้วไปที่ Discover Apps
และค้นหา **CashPilot**

นิยามแอปดูแลอยู่ที่
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot และปักหมุด
digest ของอิมเมจที่แน่นอน บอตของ TrueNAS เองจะย้ายไปรุ่นใหม่ จึงอาจ
ตามหลัง CashPilot รุ่นล่าสุดอยู่สองสามรุ่น

### Umbrel { #umbrel }

เพิ่มร้านแอปชุมชน GeiserX ใน umbrelOS: เปิด App Store คลิกเมนู
**⋯** เลือก **Community App Stores** แล้ววาง
https://github.com/GeiserX/umbrel-app-store

จากนั้นติดตั้ง CashPilot จากร้านแอปนั้น แพ็กเกจนี้ติดตั้งเฉพาะแดชบอร์ด
ผ่านเกตเวย์แอปของ Umbrel เมื่อเปิดครั้งแรก ให้ใช้รหัสผ่านที่
Umbrel แสดงเป็นโทเค็นตั้งค่า CashPilot แล้วเลือกรหัสผ่านเจ้าของ CashPilot
ของตนเอง หากต้องการเรียกใช้แอปหารายได้ ให้เชื่อมต่อเวิร์กเกอร์บนเครื่อง Linux
หรือเครื่องเสมือนแยกต่างหากจากหน้ากลุ่มเครื่อง

## รอการตรวจสอบ { #waiting-for-review }

### CasaOS { #casaos }

มี pull request ที่เปิดอยู่ในร้านแอป CasaOS:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

ระหว่างที่ยังไม่ถูก merge ให้ติดตั้งเป็นแอปแบบกำหนดเอง: ใน CasaOS เลือก App Store
แล้ว Custom Install แล้ว Import และวางเนื้อหาของ
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

ต้องใช้ CasaOS 0.4.5 ขึ้นไป ตั้งแต่รุ่นนั้น ตัวจัดการแอปสร้างบน
Docker Compose 2.23 ซึ่งอ่านนโยบายของ socket proxy จากไฟล์ได้
รุ่นที่เก่ากว่าจะทิ้งนโยบายนี้ไป แล้วเวิร์กเกอร์จะเข้าถึง Docker ไม่ได้

ไฟล์นั้นปักหมุดรุ่นที่แน่นอนไว้ ก่อน import ให้ตั้งแท็กอิมเมจทั้งสอง
(`drumsergio/cashpilot` และ `drumsergio/cashpilot-worker`) เป็นรุ่นล่าสุด
จาก https://github.com/GeiserX/CashPilot/releases นโยบายของ proxy
ในไฟล์ตาม `main` หากหน้าสถานะของเวิร์กเกอร์แจ้งว่านโยบาย
ล้าสมัย ให้ import ไฟล์อีกครั้ง

## เตรียมไว้แล้ว ยังไม่ได้ส่ง { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

แพ็กเกจพร้อมแล้วใน
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
แต่ยังไม่อยู่ในร้านแอป Runtipi หากต้องการใช้ตอนนี้ ให้เพิ่มร้านแอป GeiserX
ใน Runtipi ที่ **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

แอป CashPilot ในร้านนั้นติดตั้ง socket proxy ตัวเดียวกัน และคงชื่อ service
และโฟลเดอร์ข้อมูลของเวอร์ชันเก่าไว้ การอัปเดตจึงแทนที่ของเดิมในที่เดิม

## ระบบอื่น { #other-systems }

สำหรับระบบอื่น ให้ใช้ `docker-compose.yml` จากที่เก็บโค้ด ตามที่อธิบายใน
[เริ่มต้นใช้งาน](getting-started.md)
