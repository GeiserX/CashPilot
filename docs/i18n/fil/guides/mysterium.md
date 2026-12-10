---
source_hash: d6cbae817f72
---
# MystNodes { #mystnodes }

> **Kategorya:** Pagbabahagi ng bandwidth | **Status:** Aktibo
>
> **Website:** [mystnodes.com](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE)
>
> <small>Referral link: maaaring kumita ng komisyon mula rito ang maintainer ng CashPilotClub.</small>

## Paglalarawan { #description }

Ang MystNodes (Mysterium Network) ay isang decentralized VPN at proxy network na binuo sa teknolohiyang blockchain. Kumikita ka ng MYST token sa pamamagitan ng pagpapatakbo ng node na nagbibigay ng VPN, proxy at data scraping service sa mga user. Kailangan nito ng NET_ADMIN, SETUID at SETGID capability at ng TUN device, na ginagamit nito sa loob ng sarili nitong network namespace sa nabakurang earner bridge. May kasama itong built-in web UI para sa pamamahala ng node. Gumagana sa residential at VPS connection, pero ang referral bonus ay binabayaran lang para sa mga node sa residential IP.

## Mga tantya ng kita { #earning-estimates }

| Sukatan | Halaga |
|--------|-------|
| Buwanang saklaw | $0 - $10 (tantya) |
| Bawat | device |
| Pinakamababang payout | 5 MYST |
| Dalas ng payout | Awtomatikong on-chain settlement tuwing may 5 MYST na hindi pa nase-settle ang isang node |
| Mga paraan ng pagbabayad | Crypto |

> Kita sa MYST token. Mas malaki nang malaki ang kita ng mga residential IP. Node WebUI sa port 4449 para sa pamamahala, inilalathala lang sa makinang pinagtakbuhan nito (127.0.0.1); mula sa ibang makina, magbukas muna ng SSH tunnel (`ssh -L 4449:127.0.0.1:4449 <host>`, pagkatapos mag-browse sa `http://127.0.0.1:4449`), o maglagay ng reverse proxy sa harap (tingnan ang **WebUI address** sa ibaba). Tinatanggap ang VPS. Mahalaga: pagkatapos ng unang takbo, itakda ang iyong beneficiary (settlement) wallet sa pamamagitan ng node WebUI o CLI para tumugma sa iyong mystnodes.com account -- nagli-link nito ng on-chain na kita sa iyong cloud dashboard.

> **Isang node bawat pampublikong IP.** Mahigpit na ipinapatupad ng Mysterium ang isang aktibong node bawat pampublikong IP address. Ipapakitang offline ang mga karagdagang node sa parehong IP at walang kinikita ang mga ito. Huwag magpatakbo sa phone kung may Docker node nang tumatakbo sa parehong network. Gumamit ng magkahiwalay na pampublikong IP (hal. dual WAN, magkaibang lokasyon) para sa mga karagdagang node. Nagbabala ang Fleet bago ma-deploy ang pangalawang node sa likod ng address na mayroon nang isa.

> **Inirerekomenda ang port forwarding.** I-forward ang UDP range ng node para mapalaki ang kita; tingnan ang **Port forwarding** sa ibaba. Kung wala nito, maraming VPN at proxy session ang hindi makakakonekta, na nagpapababa ng kita. Tumatakbo ang node sa nabakurang bridge ng CashPilotClub, o sa sarili mong network (`CASHPILOT_CONTAINER_NETWORK`), kung saan ikaw ang magbibigay ng mga firewall rule (tingnan ang [Isolation](../isolation.md)), nang may `NET_ADMIN`, `SETUID` at `SETGID` capability.

## Pag-cash out { #cashing-out }

Walang button na kailangang pindutin. Nagsi-settle nang mag-isa ang bawat node sa Polygon sa sandaling mayroon na itong 5 MYST na hindi pa nase-settle, at mga 21% ang napupunta sa mga bayad (ang 20% Hermes fee at isang maliit na transaction fee), kaya humigit-kumulang 3.9 MYST ang umaabot sa beneficiary wallet bawat settlement. Inililista ng TequilAPI ng bawat node ang mga settlement nito sa /transactor/settle/history. Ang bilang na "total earnings" sa MystNodes ay saklaw lang ang huling 30 araw; hindi ito balanse ni kabuuang kita. Hindi kusang nase-settle ang bonus MYST mula sa MystNodes rewards program: i-claim ito sa Rewards page, sa loob ng 30 araw mula sa distribution ayon sa MystNodes help center.

## Mga kailangan { #requirements }

| Kailangan | Halaga |
|-------------|-------|
| Residential IP | Hindi |
| Pinakamababang bandwidth | Wala |
| Kailangan ang GPU | Hindi |
| Pinakamababang storage | Wala |
| Mga suportadong platform | Docker, Windows, Macos, Linux, Android, Browser-Extension |

## Mga tagubilin sa pag-setup { #setup-instructions }

### 1. Gumawa ng account { #1-create-an-account }

Mag-sign up sa [MystNodes](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE).

<small>Referral link: maaaring kumita ng komisyon mula rito ang maintainer ng CashPilotClub.</small>

### 2. Kunin ang iyong mga credential { #2-get-your-credentials }

Walang kailangang credential ang node mismo, at may default ang dalawa nitong setting. Nagla-log in ang CashPilotClub sa MystNodes gamit ang email at password ng account mo, sa **Settings → Earnings collection**; ang balanse at kabuuang kita ay nagmumula sa node mismo, na binabasa ng worker.

### 3. I-deploy gamit ang CashPilotClub { #3-deploy-with-cashpilot }

Sa web UI ng CashPilotClub, buksan ang **Catalog** at i-click ang **Add** sa row ng **MystNodes**, o i-click ang **+ Add service** sa itaas na bar at piliin ito roon. May gumaganang default ang dalawang field, kaya maaari mong i-click ang **Deploy MystNodes** nang ganyan na.

## Configuration ng Docker { #docker-configuration }

- **Image:** `mysteriumnetwork/myst`
- **Mga platform:** linux/amd64, linux/arm64, linux/arm/v7

### Mga environment variable { #environment-variables }

| Variable | Default | Ginagawa nito |
|---|---|---|
| `UI_ADDRESS` | `127.0.0.1` | Ang mga host address kung saan inilalathala ang WebUI (port 4449) ng node. Pinaghihiwalay ng kuwit, walang space. |
| `UDP_PORTS` | `23000:23029` | Ang mga UDP port na ginagamit ng node para sa mga session, bilang `start:end`. I-forward ang parehong range. Panatilihin itong mas mababa sa 32768 (tingnan ang *Port forwarding*). Para bumalik sa default pagkatapos itong palitan, alisin ang serbisyo sa makinang iyon (mananatili ang data volume nito) at mag-deploy muli. |

### Port forwarding { #port-forwarding }

Unang sinisikap ng bawat session na direktang maabot ang node sa UDP range nito, at bumabalik
sa hole punching kapag hindi ito magawa, na hindi nagagawa ng maraming buyer. Ginagamit lang ng node
ang range sa `UDP_PORTS` (default `23000:23029`), kaya eksaktong i-forward ang
rangeng iyon. Gumawa ng isang rule sa iyong router:

| Field | Halaga |
|---|---|
| Protocol | UDP |
| Mga panlabas na port | 23000-23029 (ang iyong `UDP_PORTS`) |
| Mga panloob na port | pareho, 23000-23029 |
| Panloob na IP | ang LAN address ng makinang nagpapatakbo ng node |

Bago ka pumili ng range, basahin ang
[Pagpili ng UDP port range](../mysterium-fence.md#choosing-the-udp-port-range):
isang port rito na hawak ng ibang program ang magpipigil sa pagsisimula ng node, at ang isang
range sa loob ng ephemeral port range ng Linux ay maaaring kunin nang sapalaran. Inililipat ba ang isang
node na na-deploy hanggang 2.0.6? Sundin ang
[Paglipat ng iyong Mysterium node sa likod ng bakod](../mysterium-fence.md).

Bigyan ang makinang iyon ng nakapirming LAN address (isang DHCP reservation), o ituturo ng rule
sa maling host pagkatapos magbago ng lease. Hindi gumagana ang UPnP: nasa likod ng
LAN fence ang node, na nagba-block sa router, kaya hindi nito mahihiling sa router ang isang
forward. Manu-manong i-forward ang range. Huling opsyon ang DMZ. Ipinapadala ng router DMZ ang
lahat ng natitirang papasok na traffic sa host ng node, na maaaring maglantad ng iba pang serbisyo
sa makinang iyon sa internet. Gumamit lang ng DMZ sa nakalaang host na walang ibang
listening service o may host firewall na nagba-block sa papasok na traffic sa labas
ng UDP range ng node.

Tumatakbo ang node sa nabakurang bridge ng CashPilotClub, at inilalathala ng worker ang range
nang 1:1 sa makina (`23000/udp` hanggang `23000/udp`, at iba pa), kaya ang forward sa
router ay kapareho ng noong nakasalo ang node sa network ng host.

Panatilihing mas mababa sa 32768 ang range. Ang mga port 32768 hanggang 60999 ang ephemeral range ng Linux: maaaring pansamantalang hawakan ng anumang program sa makina (isang DNS lookup, game client, browser) ang isa sa mga ito. Sa network ng host, nilalaktawan lang ng node ang port na may humawak, pero inilalathala ng Docker ang buong range, kaya isang port na may humawak ay sapat para pumalya ang pagsisimula ng node. Pagkatapos, ibinabalik ng worker ang dating node at sinasabi kung aling port ang may humawak.

Humigit-kumulang dalawang port ang ginagamit ng bawat session, kaya ang default na 30 port ay kayang magdala ng mga 15
session nang sabay, higit pa sa nakukuha ng isang home node. Sapat na ang range na 20 hanggang 30 port.
Mas malaki ang kapalit ng mas malawak na range at wala itong inaayos. Sa default na
userland proxy ng Docker, bawat published port ay gumagamit ng mga 2.5 MB ng memory (nagsisimula ang Docker
ng dalawang maliit na proxy process bawat port; ang 101 port ay sumukat ng mga 250 MB);
kapag `"userland-proxy": false`, walang ganoong proseso. Alinman sa dalawa,
bumabagal ang pagsisimula at pag-alis ng node sa bawat port: ang 101 port ay tumagal ng 3.7 s para
magsimula at 7.1 s para maalis, ang 300 ay 11.7 s at 19.2 s, ang 1,000 ay 51 s at
84 s. Tumatanggap ang CashPilotClub ng range na pinakamaraming 300 port. Patuloy na tumatakbo
ang node na may mas malawak na range, at tinatanggihan ang redeploy nito hanggang
mapaliit ang range. Ang node na nabibigo ang lahat ng session ay hindi kulang sa port; tingnan ang
[Mga router na nagre-rewrite ng UDP source port](#routers-that-rewrite-udp-source-ports).
Ang default ay `56000:56100` hanggang
2.0.6 at `56000:56029` sa 2.0.7 at 2.1.0, kapwa nasa loob ng ephemeral range. Pinapanatili ng node
ang range na nakatala rito sa isang redeploy, maliban kung ang rangeng iyon ay mas malawak sa
300 port. Para ilipat ito, itakda ang `UDP_PORTS` sa isang
bakanteng range na mas mababa sa 32768 bukod sa default, gaya ng `23100:23129`, palitan
ang router forward para tumugma, at mag-redeploy. Ang value na katumbas ng default ay binabasa
bilang field na hindi ginalaw, kaya mananatili ang naitalang range. Para gamitin ang
mismong default, alisin ang serbisyo sa makinang iyon (mananatili ang data volume nito)
at mag-deploy muli.

O panatilihin ang naitalang range at i-reserve ito sa host, para ihinto ng kernel
ang pagbibigay ng mga port nito sa ibang program, pagkatapos mag-redeploy nang hindi ginagalaw ang
router. Para sa
`56000:56100`, sa makinang nagpapatakbo ng node, unang basahin ang
`sysctl net.ipv4.ip_local_reserved_ports`: kung may nakalista nang mga range, idagdag
ang `56000-56100` sa mga ito, pinaghihiwalay ng kuwit, at gamitin ang buong listahang iyon sa dalawang
command sa ibaba, o aalisin ng una ang mga reservation na naroon na.

```bash
sudo sysctl -w net.ipv4.ip_local_reserved_ports=56000-56100
echo 'net.ipv4.ip_local_reserved_ports = 56000-56100' | sudo tee /etc/sysctl.d/90-mysterium-ports.conf
```

Pinapanatili ng file sa ilalim ng `/etc/sysctl.d/` ang setting pagkatapos ng reboot. Pipigilan lang ng reservation
ang kernel na kusang magbigay ng mga port na iyon: ang program sa makina
na nagba-bind sa isa sa mga ito ayon sa numero ay makakakuha pa rin nito, at pumapalya ang pagsisimula ng node
gaya ng dati. Hindi mababasa ng worker ang setting ng host (tumatakbo ito sa sarili nitong network,
na may sariling kopya), kaya mananatili ang babala ng Fleet tungkol sa range pagkatapos mo itong
i-reserve; kapag naka-reserve na ang range, mag-redeploy pa rin.

**Maaaring bawiin ng isa pang sysctl file ang reservation sa boot.** Binabasa ang mga file
ayon sa pagkakasunod at ang huling magtatakda ng `net.ipv4.ip_local_reserved_ports` ang nananaig. Kung ang
file na mas huli sa pagkakasunod, gaya ng `99-something.conf`, ay nagtatakda din nito para sa ibang
program, mawawala ang reservation mo pagkatapos ng susunod na reboot, nang walang nagsasabi
nito. Hanapin ang bawat file na nagtatakda nito:

```bash
# The file names are the "# /path" header lines; systemd-sysctl is usually not on PATH
# (older Debian without a merged /usr: /lib/systemd/systemd-sysctl)
/usr/lib/systemd/systemd-sysctl --cat-config | grep -E '^# /|reserved_ports'
# without systemd, as root so no file is skipped:
sudo grep -Rn reserved_ports /etc/sysctl.conf /etc/sysctl.d/ /run/sysctl.d/ \
  /usr/local/lib/sysctl.d/ /usr/lib/sysctl.d/ /lib/sysctl.d/ 2>/dev/null
```

Sa unang output, kabilang ang linyang `reserved_ports` sa header na nasa taas mismo nito.

Ilagay ang buong pinagsamang listahan sa isang file, i-comment out ang linya sa bawat isa pang
file na nagtatakda nito, at basahin muli ang `sysctl net.ipv4.ip_local_reserved_ports`
pagkatapos ng susunod na reboot. Kung kabilang ang ibang file sa isang package o tool na
nagre-rewrite dito, hindi magtatagal ang edit mo: bigyan na lang ang iyong file ng pangalang mas huli
sa pagkakasunod, para ang pinagsamang listahan ang huling mabasa. Sa `systemd-sysctl` (ang
unang command sa itaas), ang huling file sa output nito ang nananaig; binabasa nito
ang `/etc/sysctl.conf` sa pamamagitan lang ng `99-sysctl.conf` link, kaya ang file na may pangalang
mas huli rito, gaya ng `zz-mysterium.conf`, ay nananaig pa rin dito. Sa
`sysctl --system` nang walang systemd, binabasa ang `/etc/sysctl.conf` pagkatapos ng bawat
directory at walang pangalan ng file na mas huli rito: kung naroon ang isa pang nagtatakda, ilagay
ang pinagsamang listahan sa linyang iyon. Kung may tool na nagre-rewrite sa mismong `/etc/sysctl.conf`,
itakda ang pinagsamang listahan sa sariling mga setting ng tool na iyon, o aalisin ng susunod na rewrite
ang reservation mo.

**Maaaring i-drop ng sarili mong firewall sa `DOCKER-USER` ang mga session.** Kapag nasa
bridge na ng CashPilotClub ang node, ang packet ng customer papunta sa UDP range nito ay fi-no-forward
sa isang container, hindi na inihahatid sa mismong host. Dumaan ang mga ito sa
`DOCKER-USER` chain ng Docker. Kung nagtatapos ang chain mo sa rule na nagda-drop ng papasok mula sa
internet, gaya ng `-i <wan interface> -j DROP`, bawat session papunta sa
na-forward na range ay dina-drop roon. Magdagdag ng rule nang direkta sa itaas ng drop na iyon,
gamit ang sarili mong interface at range, at sa ibaba ng anumang deny rule na mayroon ka na,
para patuloy na mailapat ang mga ito. Ibabalik nito ang packet sa sariling mga rule ng Docker
sa halip na tanggapin ito, kaya mailalapat pa rin ang filter ng Docker para sa mga unpublished port. Hanapin ang posisyon ng drop gamit ang
`sudo iptables -L DOCKER-USER --line-numbers` at mag-insert sa numerong iyon. Ang `cp-isolated` ang bridge na ginagawa ng CashPilotClub; sa
sarili mong network (`CASHPILOT_CONTAINER_NETWORK`), gamitin ang bridge ng network na iyon:

```bash
sudo iptables -I DOCKER-USER <drop's line number> -i <wan interface> -o cp-isolated -p udp --dport <start>:<end> \
  -m conntrack --ctstate DNAT --ctorigdstport <start>:<end> -j RETURN
```

Nai-rewrite na ng Docker ang destination kapag nakarating ang packet sa
chain na ito, kaya ang `--dport` lang ay magma-match din sa ibang container na nag-ma-map ng
ibang host port sa isang port sa rangeng ito. Sinusuri rin ng `--ctorigdstport` match ang
port na pinadalhan ng packet, at tinitiyak ng `--ctstate DNAT` na ni-rewrite ito ng Docker,
na nakukuha lang ng published port. Inilalathala ng node ang range nito nang 1:1 at
hinahawakan ang mga host port na iyon, kaya ang sarili lang nitong session ang magma-match.

Pagkatapos, i-save ito kung saan binabasa ng boot ang mga rule (halimbawa
`/etc/iptables/rules.v4` kasama ang `netfilter-persistent`), sa parehong pagkakasunod, o
mawawala ito pagkatapos ng reboot. Ihambing ang na-save na file sa live chain
(`sudo iptables -S DOCKER-USER`), dahil maaari silang magkaiba, at tingnan muli ang
live chain pagkatapos ng susunod na reboot.

Kinukumpirma ito ng sariling pagsusuri ng node. Tandaan ang oras pagkatapos mismo ng pagbabago,
maghintay ng bagong session, pagkatapos basahin lang ang log mula sa oras na iyon, para
hindi mapagkamalang patunay ang mas lumang tagumpay:

```bash
T=$(date -u +%Y-%m-%dT%H:%M:%SZ)   # right after the change
# ...after a new session:
docker logs --since "$T" cashpilot-mysterium 2>&1 | grep -E 'are reachable|Failed to check manual ports'
```

Dapat ipakita nito ang `All ports [...] are reachable`. Saklaw ng linyang iyon ang mga port sa
loob ng bracket nito, kaya ihambing ang mga ito sa iyong range.

**Suriin ito.** Pagkatapos ng ilang session, sa makinang nagpapatakbo ng node:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -o 'Method:[a-z]* Success:[a-z]*' | sort | uniq -c
```

Ang `Method:manual Success:true` ay nangangahulugang naaabot ng packet ng buyer ang node sa pamamagitan ng
forward. Hindi nito pinatutunayan na gumagana ang mga session: kailangan ding lumabas ang mga
sagot ng node mula sa mga port na inianunsyo nito, at sinisira iyon ng router na nagre-rewrite ng UDP
source port habang nananatiling `true` ang linyang ito (tingnan ang
[Mga router na nagre-rewrite ng UDP source port](#routers-that-rewrite-udp-source-ports)).
Ang mga linyang `Method:manual Success:false` lang, na bawat isa ay sinusundan ng
`Method:holepunching`, ang nangangahulugang hindi gumagana ang forward. Patuloy na nag-uulat ang `/nat/type` ng node ng
`prcone` gumagana man o hindi ang forwarding, kaya huwag itong gawing batayan.

Sinusuri din ito ng CashPilotClub, bawat 30 minuto. Kapag may hindi bababa sa limang
nabigong direktang koneksyon ang isang node at walang kahit isang matagumpay sa huling 6 na oras, inililista ito ng
dashboard sa ilalim ng **Needs fixing** kasama ang range at address na dapat i-forward.
Kusang nawawala ang item kapag may session nang direktang kumonekta. Hindi mina-markahan ang node na
wala pang session. Ni-re-reload ng dashboard ang listahan nito bawat oras, o kapag
binuksan mo ito.

Sa parehong ikot na 30 minuto, nagtatanong din ang worker sa node mismo, read-only,
para sa monitoring status ng Mysterium at sa huling limang session na nakumpleto. Inililista nito
ang node sa ilalim ng **Needs fixing** kapag `failed` ang monitoring status,
at kapag ang limang session na iyon ay bawat isa ay natapos pagkalipas ng mga isang minuto nang walang naipadalang data. Kapag
naalis na sa usapin ang nawawalang `/dev/net/tun` o `SETUID`/`SETGID`, kapwa itinuturo ng dalawa ang
problema sa susunod na seksyon.

### Mga router na nagre-rewrite ng UDP source port { #routers-that-rewrite-udp-source-ports }

**Sintomas.** Online ang node, sinasabi ng port check nito na
`All ports [...] are reachable` at ipinapakita ng log ang `Method:manual Success:true`, pero walang
kinikita ito. Natatapos ang bawat session pagkalipas ng mga 60 segundo nang 0 byte sa alinmang direksyon:

```bash
docker exec cashpilot-mysterium wget -qO- \
  'http://127.0.0.1:4050/sessions?direction=Provided&status=Completed&page_size=10' \
  | grep -o '"duration":[0-9]*,"bytes_received":[0-9]*,"bytes_sent":[0-9]*'
```

Sumasagot ang `/node/monitoring-status` ng `{"status":"failed"}`,
ipinapakita ng `/node/monitoring-agent-statuses` ang `connect_fail` nang walang
`tun_device_problem`, naglo-log ang STUN check ng node ng `NATType:restricted` kung saan ang
gumaganang linya ay nagbibigay ng `full`
(`docker logs cashpilot-mysterium 2>&1 | grep -o 'NATType:[a-z]*' | sort | uniq -c`),
at humihinto ang discovery ng Mysterium sa pag-alok ng node sa karamihan ng buyer. Halos magkapareho ang hitsura ng nawawalang
`SETUID`/`SETGID` o `/dev/net/tun`; alisin muna ang mga iyon sa usapin
gamit ang [seksyon sa ibaba](#running-but-not-earning-monitoring-failed-quality-0).

**Dahilan.** Gumagamit ang router sa harap ng makina ng address-dependent
mapping na nag-o-on pagkatapos ng papasok na traffic. Habang walang pumapasok
sa isang external port P, pinapanatili ng mga outgoing flow mula sa P ang numero nito. Sa sandaling may anumang packet
mula sa labas na dumating sa P, bawat susunod na outgoing flow mula sa P papunta sa ibang
address ay lalabas nang may na-rewrite na source port. Nangyayari ito umabot man o hindi ang
packet sa kahit ano: apektado din ang mga port na dinada-drop ng firewall ng host.

Eksaktong iyon ang ginagawa ng bawat Mysterium session. Bago ang isang session, ipinapadala ng port
check ng node sa isang echo server ang packet papasok sa session port, kaya
mina-markahan na ang port na iyon. Sumasagot pagkatapos ang node sa buyer mula sa port na iyon, nire-rewrite ng router
ang source port ng sagot, at dinada-drop ito ng client ng buyer, dahil nagmula ito
sa port na hindi kailanman inialok ng node. Naitatag ang session, hindi nakapagdala ng kahit
isang byte, at nagti-time out. Gumagana ang inbound sa buong proseso, kaya pumapasa ang bawat pagsusuri na
inbound lang ang tinitingnan. Hindi nakakatulong ang mas malawak na `UDP_PORTS` range: mina-markahan ng bawat session
ang sarili nitong port bago nito ito gamitin.

Nagre-reserve rin ang ilan sa mga box na ito (madalas na ISP fibre box na may built-in na router)
ng outgoing UDP port nang magkapares: kapag ni-map nila ang port P, hinahawakan din nila ang P XOR 1
(23000 at 23001, 23002 at 23003), at ang susunod na flow mula sa partner port
ay lalabas nang may random na port. Totoo iyon pero pangalawa. Sa sarili nito, ilang porsiyento lang
ng mga port ang ni-rewrite, at halos wala sa isang malawak na range.

**Kumpirmahin ito.** Ang pagsusuring magpapatunay ay magpadala ng isang packet papasok sa isang port mula
sa ibang network, pagkatapos itanong sa isang pampublikong STUN server kung aling port ang nakikita nito para sa isang flow
palabas mula sa parehong port. Kailangan nito ng pangalawang makina sa labas ng home network mo
(phone hotspot, VPS, linya ng kaibigan) at ilang minuto nang nakahinto ang node,
dahil hinahawakan ng node ang bawat port sa `UDP_PORTS`. Nagbibigay ang CashPilotClub ng
maliit na script para sa STUN na bahagi, na walang dependency bukod sa Python 3:
[`scripts/stun_port_pair.py`](https://github.com/GeiserX/CashPilot/blob/main/scripts/stun_port_pair.py).
Patakbuhin ito sa Linux host na may Docker Engine: naglalagay ang Docker Desktop (macOS, Windows)
ng sarili nitong NAT sa harap ng bawat container, na nagre-rewrite ng bawat port anuman
ang gawin ng router.

1. Sa makina ng node, kunin muna ang script at ang image, para walang
   kailangang i-download habang bago pa ang estado ng router:

    ```bash
    curl -fsSLo /tmp/stun_port_pair.py \
      https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
    docker pull python:3.15.2-alpine
    ```

2. Pumili ng dalawang odd port sa `UDP_PORTS`, halimbawa `23011` at `23021`, at ihinto ang
   node gamit ang **Stop** sa dashboard ng CashPilotClub. Ang plain na `docker stop` ay hindi
   naitatala bilang paghinto na sinadya mo, kaya maaaring simulan muli ng worker ang node sa
   kalagitnaan ng pagsusuri. Odd port, dahil sinusuri muna ng script ang odd port
   ng bawat pares: pangalawa ang even partner nito, at maaaring i-rewrite ng pairing effect
   sa ibaba ang iyon nang walang packet mula sa labas.
3. Mula sa panlabas na makina, magpadala ng isang packet sa `23021` sa iyong pampublikong address
   (at wala sa `23011`):
   `echo x | nc -u -w1 <your public IP> 23021`.
   Hindi masasabi ng `nc` kung nakarating ang packet. Para sigurado, bantayan ito sa
   makina ng node habang ipinapadala mo ito:
   `sudo tcpdump -ni any -c 1 udp port 23021`. Kung walang lumabas, napunta
   ang packet sa maling address o hindi saklaw ng forward ang port na iyon, at
   walang pinatutunayan ang dalawang port na kapwa nagbalik na `kept`.
4. Sa loob ng isang minuto, sa makina ng node, patakbuhin ang script sa dalawang pares sa
   network ng host:

    ```bash
    docker run --rm --network host -v /tmp/stun_port_pair.py:/t.py:ro \
      python:3.15.2-alpine sh -c 'python /t.py --start 23010 --pairs 1; python /t.py --start 23020 --pairs 1'
    ```

5. Simulan muli ang node gamit ang **Start** sa dashboard.

Basahin lang ang dalawang odd port. Sa router na may ganitong mapping, nagbabalik ang `23021` na
`REWRITTEN` at nagbabalik ang `23011` na `kept`. Sa gumaganang router, pinapanatili ng dalawa ang
numero nila. Kung na-rewrite din ang `23011`, ulitin ang hakbang 2 hanggang 5 gamit ang dalawa pang
odd port: ilagay ang bagong port sa `nc` at `tcpdump` command ng hakbang 3, at
bigyan ang bawat `--start` sa hakbang 4 ng even number na nasa ibaba mismo ng isa sa dalawa mong
port. Ganyan din kapag hindi nilalaman ng iyong `UDP_PORTS` range ang mga port na ito. Kung bawat port ay nagbabalik na na-rewrite,
may nagre-rewrite ng bawat port; tingnan sa ibaba.

Kapag pinatakbo nang walang papasok na packet, ang pairing effect lang ang nakikita
ng script. Gumagana pa rin ito para roon, sa loob ng network namespace ng node habang
tumatakbo ang node:

```bash
curl -fsSLo /tmp/stun_port_pair.py \
  https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
docker run --rm --network container:cashpilot-mysterium \
  -v /tmp/stun_port_pair.py:/t.py:ro python:3.15.2-alpine python /t.py
```

Sa router na nagpapares din ng mga port, nagbabalik na na-rewrite ang even port ng bawat pares:

```
34101 -> 34101  kept
34100 -> 46948  REWRITTEN
34103 -> 34103  kept
34102 -> 46950  REWRITTEN
```

Sa gumaganang linya, nagbabalik ang bawat port nang may sarili nitong numero. Kapag bawat port
ay nagbabalik na na-rewrite, hiwalay na sinasabi ito ng script: iyon ay NAT na
nagre-rewrite ng bawat port (symmetric NAT, carrier-grade NAT, VPN, o sariling NAT ng Docker
Desktop). Sinusukat lang ng pagsusuri ang mga port na walang forward, kaya hindi nito
sinasabi kung umaabot sa node ang iyong forward ng `UDP_PORTS`: ang sariling port check ng node ang nagsasabi nito. Sa likod ng carrier-grade NAT, walang forward ang umaabot dito; sa likod ng VPN,
umaabot lang ang forward kung nagfo-forward ang provider nito sa iyo ng UDP port.
Lalabas ang script nang may
0 kapag nasuri ang bawat pares at pinanatili ng bawat port ang numero nito, 1 kapag may isang
na-rewrite, 2 kapag walang STUN server na sumagot, at 3 kapag walang na-rewrite
pero may pares na hindi nasuri nang buo (isang port na hindi makapag-bind o walang
nakuha na sagot), kaya walang sinasabi ang resulta tungkol sa pairing; patakbuhin ito muli nang may
ibang `--start`. Lalabas ito nang may 4 kapag ang `--start` at `--pairs` ay hindi nagbibigay ng totoong
port, at 5 kapag hindi makapagbukas ng socket ang makina. Sinusubukan muna nito ang STUN server ng Google at ang sa Cloudflare kapag
hindi sumagot ang Google. Nagpapadala lang ito ng ilang packet sa pampublikong STUN server; hindi nito
ginagalaw ang node. Pinipili ng `--start` ang unang port na susuriin (default 34100);
panatilihin ito sa labas ng `UDP_PORTS`, na ang mga port ay hinahawakan ng node.

**Alisin sa usapin ang sariling NAT ng host.** Dumaan din ang packet ng container sa
NAT ng Docker sa host bago makarating sa router. Pinapanatili ng NAT na iyon ang source port
maliban kung may dalawang flow na magsalungat dito, na bihira, pero pagkatapos pipili ito ng iba at
iniulat ng script ang `REWRITTEN` kahit maayos ang router. Umuulit ang
rewrite ng router, hindi umuulit ang salungatan, kaya patakbuhin ang script nang dalawang beses. (Ang pagsusuring magpapatunay
sa itaas ay tumatakbo sa network ng host at hindi dumaan sa NAT ng Docker.)
Para makita ito nang direkta, tingnan ang connection table ng host sa loob ng isang minuto pagkatapos ng isang
takbo (bilang root sa host, nang naka-install ang `conntrack` tool):

```bash
conntrack -L -p udp --orig-port-src 34100
```

Ang ikalawang kalahati ng linya ang sagot ayon sa inaasahan ng host. Kapag ang
`dport=` nito ay `34100` pa rin, ipinadala ng host ang packet palabas sa sarili nitong port at
nangyari ang rewrite paglampas nito, sa router. Kapag magkaiba, binago ito ng NAT ng host,
at walang sinasabi ang pagsusuri tungkol sa router.

**Ayos.** Hindi nakakatulong ang mas malawak na `UDP_PORTS` range sa ganitong uri ng router (tingnan
ang *Dahilan*). Ang gumagana:

1. **Bridge mode na may sarili mong router.** Ilagay ang ISP box sa bridge mode (tinatawag ito ng ilang
   ISP na ONT mode o "router off") at mag-NAT sa sarili mong router
   na nagpapanatili ng source port at nag-ma-map nang independyente sa endpoint (ang
   madalas tawaging endpoint-independent mapping o "full cone" NAT); ginagawa ito ng karamihan sa
   Linux-based router at OpenWrt. Pagkatapos, i-forward ang `UDP_PORTS` sa iyong router
   sa halip. Kung may setting ang ISP box mismo na may isa sa mga pangalang iyon, maaaring sapat nang
   i-on ito. Kapalit: magiging offline ang buong bahay nang ilang minuto,
   at maaaring kailanganin ang tulong ng ISP.

Sinubukan nang walang tagumpay: laktawan ang port check ng node. Kapag may
`traversal = "holepunching"` sa `config-mainnet.toml` ng node, nilalaktawan ng node
ang manual method at ang port check nito, at bumabalik sa hole punching.
Sa apektadong node, tumakbo ito nang 90 minuto: bawat config exchange ay nag-log ng
`Method:holepunching Success:true`, pero walang buyer na kailanman kumumpirma at walang
session na nagsimula, at nanatiling failed ang monitoring. Huminto ang mga pagtatangka pagkatapos
ng config reply ng node sa pamamagitan ng NATS, bago ang anumang packet sa pagitan ng mga peer, kaya bahagi
ng dahilan ay maaaring nasa panig ng buyer; hindi pa ito ganap naipaliliwanag. Hindi namin
inirerekomenda ito.

Patakbuhin muli ang pagsusuring magpapatunay pagkatapos ng pagbabago. Sa sandaling mapanatili ng port na
nakatanggap ng papasok na packet ang numero nito,
muling bibigyan ng score ng monitoring ng Mysterium ang node sa loob ng ilang oras, magdadala ng data ang susunod na mga session,
at kusang mawawala ang item sa **Needs fixing**.

### WebUI address { #webui-address }

Tumatakbo ang node sa sarili nitong network namespace sa nabakurang bridge ng CashPilotClub.
Nakikinig ang WebUI nito sa bawat address sa loob ng namespace na iyon, at inilalathala ng worker ang
port 4449 sa mga host address sa `UI_ADDRESS`. Bilang default,
`127.0.0.1` lang iyon: walang nasa labas ng makina ang makakaabot dito, at hindi ito kailangan ng
CashPilotClub. Binabasa ng worker ang balanse at kabuuang kita ng node mula sa sariling Tequila API ng node, sa loob ng container.

Para maglagay ng reverse proxy sa harap, idagdag ang iisang address na kinokonektahan ng proxy at
panatilihing una ang `127.0.0.1`, halimbawa `127.0.0.1,172.18.0.1`:

- **Proxy sa Docker sa parehong makina:** ang gateway ng Docker
  network ng proxy (`docker network inspect <network> --format '{{(index .IPAM.Config 0).Gateway}}'`).
  Ang mga container lang sa network na iyon ang makakaabot dito. Gawin ang network na iyon bago
  ma-deploy ang node: tumatanggi ang Docker na maglathala sa address na wala
  sa host, at pumapalya ang deploy.
- **Proxy sa ibang makina:** ang LAN address ng makinang ito. Makakaabot na ang anumang nasa LAN
  sa WebUI. Dumaan ang published port sa forwarding ng Docker,
  kaya hindi ito nililimitahan ng host `INPUT` rule; limitahan ito gamit ang rule sa
  `DOCKER-USER` chain, o panatilihin ang proxy sa parehong makina.

Huwag kailanman gamitin ang `0.0.0.0`: inilalathala niyon ang WebUI sa bawat address ng makina.
Hindi kailanman inilalathala ang Tequila API (4050); naaabot ito ng WebUI mula sa loob
ng node.

Ang WebUI page na walang katapusang naglo-load mula sa ibang makina ay nangangahulugang may isang bagay sa
path na tahimik na nagda-drop ng request: NAT, hypervisor na walang port forward, o
firewall. Naghihintay ang browser hanggang mag-time out ito. Suriin ang dalawang bagay. Una,
nakalathala ba ang 4449 sa address na binuksan mo (ipinapakita ng `docker ps` ang mga binding)? Kung
hindi, agad na nagpapakita ang plain na LAN ng "connection refused", pero ang NAT o
firewall sa pagitan ay ginagawa itong walang katapusang paghihintay. Ikalawa, kung
nakalathala roon ang 4449, may firewall pa rin sa path na nagda-drop dito: payagan ito sa
`DOCKER-USER` chain, o i-forward ito sa hypervisor. Iniiwasan ng SSH tunnel
(`ssh -L 4449:127.0.0.1:4449 <host>`, pagkatapos mag-browse sa `http://127.0.0.1:4449`)
ang dalawa.

Nagli-link ang button na **Node settings** sa my.mystnodes.com sa lokal na IP na iniulat ng node.
Para sa node sa bridge ng CashPilotClub, karaniwang panloob na address ng container iyon,
kaya hindi mabuksan ng button ang WebUI. Gumamit na lang ng SSH tunnel
([mysteriumnetwork/node#3535](https://github.com/mysteriumnetwork/node/issues/3535)).

Itakda ito sa deploy form at i-redeploy ang node ng makinang iyon; pinapanatili ng bawat worker ang
sarili nitong value. Para bumalik sa loopback lang, ilagay ang `localhost`: itinuturing ng form na
hindi ginalaw ang prefilled na `127.0.0.1` at pinapanatili ang address na naitala para sa
makinang iyon.

### Pahina ng Activity { #activity-page }

May sariling network namespace ang node, kaya binabasa ito ng pahinang [Activity](../activity.md)
gaya ng ibang earner. Ang traffic na ifino-forward ng node para sa mga VPN
customer ay iniruruta ng kernel sa loob ng namespace na iyon at hindi lumalabas
doon.

## Troubleshooting { #troubleshooting }

### "Tumatakbo pero hindi kumikita": monitoring failed, quality 0 { #running-but-not-earning-monitoring-failed-quality-0 }

**Sintomas.** Naka-up ang container at normal ang hitsura ng mga log nito. Nag-e-email sa iyo ang MystNodes ng
*"pansamantala naming hindi masubaybayan ang status nito"*. Walang ipinapakitang quality
score ang dashboard, at hindi gumagalaw ang kita.

**Dahilan.** Hindi maitaas ng node ang VPN interface nito. May dalawang paraan na nangyayari
iyon, at magkapareho ang hitsura ng mga ito mula sa labas: nagsisimula pa rin ang node, nagre-rehistro pa rin
ito at iniaadvertise pa rin nito ang sarili sa network, at walang dinadalang traffic.

1. **Nawawala ang `/dev/net/tun` sa container.** Naghahain ang Mysterium ng `wireguard`
   at `dvpn` sa pamamagitan nito.
2. **Kulang ang container ng `SETUID` at `SETGID` capability.** Tumatakbo ang node
   bilang root at kino-configure pa rin nito ang interface at firewall nito sa pamamagitan ng
   `sudo ip ...` at `sudo iptables ...`. Nagpapalit ang sudo ng uid at gid habang ginagawa ito,
   at hindi magagawa iyon ng container na sinimulan nang may `--cap-drop ALL` maliban kung idagdag muli ang dalawang
   capability na iyon. Maaaring naroon at tama ang device at hindi pa rin ito magagamit ng node.

**Kumpirmahin ito.** Itanong sa node mismo. Hindi inilalathala sa host ang Tequila API (4050) nito,
kaya magtanong mula sa loob ng container:

```bash
docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-agent-statuses
```

Ganito ang hitsura ng nawawalang device (dahilan 1):

```json
{"statuses":{"data_transfer":{"tun_device_problem":14},
             "scraping":{"tun_device_problem":14},
             "monitoring":{"connect_fail":5,"tun_device_problem":1}}}
```

Kapag naroon ang device at nawawala ang mga capability (dahilan 2), nag-uulat ang node
ng `connect_fail` lang:

```json
{"statuses":{"data_transfer":{"connect_fail":2},
             "monitoring":{"connect_fail":2},
             "scraping":{"connect_fail":4}}}
```

Sa dalawang kaso, nagbabalik ang `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-status` ng
`{"status":"failed"}`.

Pagkatapos, suriin ang bawat dahilan. Tumatakbo ang dalawang command sa loob ng sariling limitasyon ng container, kaya
pumapalya ang mga ito eksakto kung kailan pumapalya ang node:

```bash
docker exec cashpilot-mysterium ls -l /dev/net/tun
# "No such file or directory" means cause 1

docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
# "sudo: PERM_SUDOERS: setresuid(-1, 1, -1): Operation not permitted" means cause 2
```

Ipinapakita rin ang dahilan 2 sa container log, sa pagsisimula at nang isang beses sa bawat sinubukang
session:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'   # anything above 0
```

**Ayos.** Kung ang CashPilotClub ang nag-deploy ng container, **i-redeploy ang Mysterium mula sa
dashboard** sa CashPilotClub v1.36.6 o mas bago, nang nasa parehong bersyon ang worker.
Inililista ng dashboard ang node sa ilalim ng **Needs fixing** nang may **Redeploy** button.
Idinedeklara ng katalogo ang device at ang mga capability, inilalapat ng redeploy ang dalawa,
at muling ginagamit ang `mysterium-data` volume, kaya pinapanatili ng node ang identity nito.

Suriin muna ang mount:
`docker inspect cashpilot-mysterium --format '{{range .Mounts}}{{.Type}} {{.Name}}{{.Source}}{{println}}{{end}}'`.
Kung `bind` ang sinasabi nito, ginawa o binago ang container sa labas ng CashPilotClub at
ililipat ito ng redeploy sa `mysterium-data` volume, na may ibang
identity. Gamitin ang manu-manong hakbang sa ibaba para sa container na iyon.

Para sa container na ginawa sa labas ng CashPilotClub, gawin muli ito nang may device at
tatlong capability. I-mount ang **parehong** data directory o volume na ginagamit ng container
ngayon (`docker inspect cashpilot-mysterium --format '{{json .Mounts}}'`); nagsisimula ng bagong node identity ang
ibang directory o volume.

```bash
docker create --name cashpilot-mysterium \
  --network cashpilot-isolated --restart no --runtime runc \
  -p 127.0.0.1:4449:4449 -p 23000-23029:23000-23029/udp \
  --cap-drop ALL --cap-add NET_ADMIN --cap-add SETUID --cap-add SETGID \
  --device /dev/net/tun \
  --security-opt no-new-privileges:true \
  -v /path/to/your/myst/data:/var/lib/mysterium-node \
  mysteriumnetwork/myst:1.39.9-alpine \
  --ui.address=0.0.0.0 --tequilapi.address=127.0.0.1 \
  --firewall.protected.networks=10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,127.0.0.0/8,100.64.0.0/10,169.254.0.0/16 \
  --udp.ports=23000:23029 \
  service --agreed-terms-and-conditions
```

Kung may reverse proxy na umaabot sa WebUI ng node na ito, magdagdag ng `-p <address>:4449:4449` para sa
bawat address na kinokonektahan nito. Saklaw lang ng guard ng worker ang mga node na na-deploy ng CashPilotClub, kaya ginagawa lang ang manu-manong container na ito, hindi sinisimulan, at wala itong
restart policy: hindi dapat itong simulan ng Docker bago nailagay ng worker ang bakod. Ngayon at pagkatapos ng bawat reboot,
simulan ito lang kapag naroon na ang host rule ng bakod (nftables backend; sa `iptables-legacy`, subukang
`sudo iptables-legacy -t mangle -S CP-IN | grep -q host` sa halip):

```bash
sudo nft list table ip cashpilot 2>/dev/null | grep -q 'comment "host"' \
  && docker start cashpilot-mysterium || echo "fence not in place: node left stopped"
```

Sinusuri nito na naroon ang table, hindi ang bawat rule dito, gaya ng ginagawa ng worker. Hindi kinukuha ng redeploy mula sa dashboard ang container na ito: sa likod
ng Docker socket proxy, hindi kayang ihinto o alisin ng worker ang container na hindi
nito sinimulan, kaya pumapalya ang redeploy hanggang alisin mo ito nang sarili. Pinapanatili ng node
na dine-deploy ng worker ang identity nito sa `mysterium-data` volume, kaya ito ay
bagong node maliban kung may data na ng node na ito ang volume na iyon.

Tiyaking gumana ang pagbabago:

```bash
docker exec cashpilot-mysterium sh -c 'ip tuntap add dev probe mode tun && echo TUN_OK && ip link del probe'
docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'        # expect 0
docker logs cashpilot-mysterium 2>&1 | grep -i wireguard | tail -3   # expect "Wireguard: started"
```

**Ligtas ang identity mo.** Nasa naka-mount na data directory ito
(`/var/lib/mysterium-node/keystore/`), hindi sa container, kaya pinapanatili ng muling paggawa ng
container ang parehong node identity at ang naipong reputasyon nito. Kumpirmahin
gamit ang `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/identities`
(nakikinig lang ang Tequila API sa loob ng node); hindi dapat magbago ang address.

**Sa host**, dapat may `/dev/net/tun` (`ls -l /dev/net/tun`). Kung wala
ito, i-load ang module gamit ang `modprobe tun`.

Tumatagal ang sariling monitoring ng MystNodes bago muling bigyan ng score ang isang node pagkatapos ng ayos. Maglaan ng
ilang oras bago hatulan ito ayon sa dashboard sa halip na ayon sa sarili nitong
`monitoring-agent-statuses`.

> **Naayos na sa katalogo.** Idinedeklara na nito ang `/dev/net/tun` mula v1.5.1 at ang
> `SETUID` at `SETGID` capability mula v1.36.6, kaya nakakakuha ng lahat nito ang container na
> dine-deploy ng CashPilotClub. Pinapanatili ng container na na-deploy bago iyon ang lumang anyo nito
> hanggang i-redeploy mo ito mula sa UI.
