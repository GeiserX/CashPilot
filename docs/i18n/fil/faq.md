---
source_hash: 2da8fc5b17e3
---
# Mga madalas itanong { #faq }

**Ligtas ba ang bandwidth sharing?**

Karaniwang nagruruta ang mga bandwidth sharing service ng lehitimong traffic (market research, ad verification, paghahambing ng presyo, content delivery) sa pamamagitan ng iyong koneksyon. Gayunpaman, ibinabahagi mo ang iyong IP address, kaya basahing mabuti ang terms of service at privacy policy ng bawat serbisyo bago mag-sign up. Para sa ilang serbisyo, opsyon ang pagpapatakbo ng mga ito sa isang VPS sa halip na sa residential IP. **Hindi ito legal na payo -- kumonsulta sa mismong mga serbisyong balak mong gamitin at, kung kailangan, humingi ng hiwalay na legal na payo tungkol sa iyong hurisdiksyon.**

**Magkano ang maaari kong kitain?**

Malaki ang pagkakaiba-iba ng kita ayon sa lokasyon, ISP, bilang ng device, at kung aling mga serbisyo ang pinapatakbo mo. Sinusubaybayan ng dashboard ang aktwal mong kita sa paglipas ng panahon para ma-optimize mo ang iyong setup.

**Maaari ba akong magpatakbo sa isang VPS o cloud server?**

May mga serbisyong nangangailangan ng residential IP at hindi magbabayad sa (o magba-ban ng) mga VPS/datacenter IP. Inililista ng katalogo ang "residential IP" sa ilalim ng kailangan nila. Ang mga serbisyong gumagana sa VPS ay magandang paraan para lumaki nang hindi nagdadagdag ng hardware sa bahay.

**Paano iniimbak ang mga credential?**

Naka-encrypt ang lahat ng credential ng serbisyo sa SQLite database gamit ang Fernet key na nakaimbak sa `/data/.fernet_key`, na awtomatikong ginagawa sa unang takbo. Nakatira ang database file sa naka-mount na Docker volume (`cashpilot_data:/data`). Natatanggap ng container ng serbisyo ang mga credential na kailangan nito, at ang server mismo ay nagsa-sign in sa ilang provider gamit ang mga na-save mo (halimbawa Honeygain, Earn.fm at Bitping) para basahin ang balanse mo.

Tandaan na iba ang key na ito sa `CASHPILOT_SECRET_KEY`, na nagsa-sign lang ng mga login session.

### Pag-backup ng encryption key { #backing-up-the-encryption-key }

Mababawi mo lang ang iyong mga credential hangga't nandiyan ang `/data/.fernet_key`. Kapag nawala mo ang file na iyon, kailangan mong ilagay muli ang bawat credential, dahil walang paraan para i-decrypt ang mga naka-imbak na value kung wala ito.

```bash
# Back it up (if the key lives outside the data folder, back up that file or secret instead)
docker exec cashpilot-ui cat /data/.fernet_key

# Restore onto a fresh volume: save the value in the .env file beside your
# compose file, so every start reads it, then start CashPilot.
echo 'CASHPILOT_ENCRYPTION_KEY=<the value you saved>' >> .env
docker compose up -d
```

Panatilihin ang value sa `.env`, o ilipat ito sa isang key file ([gabay](encryption-key.md)). Hindi isinusulat ng CashPilotClub sa `/data` ang key mula sa variable, kaya ang susunod na pagsisimula nang wala ito ay walang key na makakabasa sa mga na-restore na credential, at tumatanggi itong magsimula. Laging nananaig ang file sa `/data` sa environment variable, kaya ang pagtatakda ng `CASHPILOT_ENCRYPTION_KEY` sa isang instance na may key na ay walang binabago at ligtas. Pinipigilan ang pagsisimula ng key na walang nade-decrypt na kahit isa sa mga naka-imbak na credential, kaya hindi makakalusot ang maling value.

Para tuluyang mailayo ang key sa data folder, tingnan ang [Encryption key sa labas ng data folder](encryption-key.md).

Kung hindi talaga maisulat ng CashPilotClub ang key sa disk, dahil hindi masusulatan o hindi naka-mount ang `/data`, tumatanggi itong magsimula sa halip na i-encrypt ang iyong mga credential gamit ang key na mawawala sa susunod na restart. Itakda ang `CASHPILOT_ALLOW_EPHEMERAL_KEY=true` kung talagang iyon ang gusto mo.

<a id="forgot-password"></a>

### Nakalimutan ang password o username { #forgot-password-or-username }

Walang reset sa e-mail ang CashPilotClub. Ang nagpapatakbo ng server ang nagre-reset ng password mula sa console ng container ng CashPilotClub UI. Hindi naaapektuhan ang iyong mga serbisyo, kita at naka-save na credential: naka-encrypt ang mga ito gamit ang `/data/.fernet_key`, hindi gamit ang iyong password.

Kailangan ng command na `python -m app.users` ang CashPilotClub 2.3 o mas bago (sa 4.0+, `cashpilot users` ang native na command at gumagana pa rin ang `python -m app.users` bilang compatibility alias). Sa 2.2 o mas luma, pumapalya ito nang may `No module named app.users`. Mag-update muna: sa Docker Compose, palitan ang mga tag na `drumsergio/cashpilot` at `drumsergio/cashpilot-worker` sa `2.3` o mas bago (ang pin gaya ng `2.2` o `2.2.9` ay nananatili sa release na iyon), pagkatapos patakbuhin ang `docker compose up -d` ([Pag-update ng CashPilotClub](getting-started.md#updating-cashpilot)). Sa Unraid, i-update ang container.

1. Ilista ang mga account. Ipinapakita rin nito ang username na nakalimutan mo. Case-sensitive ang mga username.

    ```bash
    docker exec -it cashpilot-ui python -m app.users list
    ```

2. Magtakda ng bagong random na password para sa account. Palitan ang `alice` ng username mula sa hakbang 1.

    ```bash
    docker exec -it cashpilot-ui python -m app.users reset-password alice
    ```

    Kapag iisa lang ang may-ari, maaari mong alisin ang username, at ire-reset ng command ang may-aring iyon. Kung nagsisimula ang username sa `-`, maglagay ng `--` bago ito: `reset-password -- -alice`.

    Ipinapakita ng command ang bagong password nang isang beses.

3. Agad na sina-sign out ng pag-reset ang user na iyon sa lahat ng browser. Hindi mo kailangang i-restart ang container. Sa mga bersyong mas luma sa 4.0.5, patakbuhin ang `docker restart cashpilot-ui` pagkatapos ng pag-reset para matapos ang mga session.
4. Mag-sign in gamit ang bagong password, pagkatapos palitan ito mula sa avatar menu (kanang itaas), **Change password** (Palitan ang password).

Nakadepende ang pangalan ng container sa kung paano mo in-install ang CashPilotClub:

| Install | Container ng UI |
|---|---|
| `docker-compose.yml`, CasaOS | `cashpilot-ui` |
| Unraid | `cashpilot` (`docker exec -it cashpilot python -m app.users list`) |
| Runtipi | isang ginawang pangalan; ipinapakita ito ng `docker ps` |

May console button din para sa container ang Portainer, Unraid at CasaOS. Hindi kailangan ng command ang input sa terminal, kaya gumagana rin ito roon.

Para palitan ang username:

```bash
docker exec -it cashpilot-ui python -m app.users rename OLD NEW
```

Sinusunod ng bagong pangalan ang patakaran sa pagpaparehistro: 3 hanggang 32 titik, numero, `_` o `-`. Mag-sign out at mag-sign in muli para makita ito.

**Pagkatapos ng pinaghihinalaang compromise**, halimbawa isang nawalang backup na may hawak ng `/data/.secret_key`, hindi sapat ang pag-reset ng password lang. Ang sinumang may hawak ng key na iyon ay makakapag-sign ng valid na login cookie, at hindi iyon napipigilan ng reset. Palitan ang key, pagkatapos i-restart ang container ng UI. Nire-restart lang ito ng `&&` kapag nakalagay na ang bagong key; kung may ipinapakitang error ang command, ayusin muna iyon:

```bash
docker exec cashpilot-ui python -m app.users rotate-session-key && docker restart cashpilot-ui
```

Pagkatapos ng restart, nasa-sign out ang bawat browser, at muling nagsa-sign in ang lahat gamit ang kanilang password. Hindi naaapektuhan ang mga naka-save na credential. Kung ikaw mismo ang nagtakda ng `CASHPILOT_SECRET_KEY` o `CASHPILOT_SECRET_KEY_FILE`, tumatanggi ang command at walang isinusulat: sa halip, maglagay ng bagong random na value sa `CASHPILOT_SECRET_KEY`, o sa file na tinutukoy ng `CASHPILOT_SECRET_KEY_FILE`, at gawing muli ang container. Hindi nakikita ng `docker run` mula sa image ang mga variable na iyon at hindi ito makakatanggi, kaya gamitin ang `docker exec` sa container ng UI.

Tinatapos ng bagong key ang mga pekeng cookie, pero hindi ang ginawa ng umaatake habang nasa loob siya. Dalawa pang hakbang:

1. Patakbuhin ang `docker exec cashpilot-ui python -m app.users list`. Walang screen sa dashboard na nagbubura ng account. Para sa bawat account na hindi mo kilala, patakbuhin ang `docker exec cashpilot-ui python -m app.users reset-password -- NAME` na ang username nito ang kapalit ng `NAME`, para hindi na gumana ang password nito at agad na matapos ang mga bukas na session nito. Sa mga bersyong mas luma sa 4.0.5, patakbuhin ang `docker restart cashpilot-ui` pagkatapos ng pag-reset para matapos ang mga session. Para burahin din ang account, itakda ang `CASHPILOT_ADMIN_API_KEY` sa server (ipinapakita sa [Configuration](configuration.md#the-api-schema) kung paano ito gamitin) at patakbuhin ang `curl -X DELETE -H "Authorization: Bearer $CASHPILOT_ADMIN_API_KEY" http://localhost:8080/api/users/ID`, na ang numero mula sa column na `ID` ng listahan ang kapalit ng `ID`. Patakbuhin ito sa computer na nagpapatakbo ng dashboard, gamit ang sarili mong port kung binago mo ito. Mula sa ibang computer, palitan ang `http://localhost:8080` ng buong `https://` address ng dashboard, kasama ang path prefix kung mayroon. Nagtatapos ang address sa path prefix: huwag isama ang anumang page gaya ng `/login` at ang slash sa dulo, halimbawa `https://pilot.example.com/cashpilot`. Huwag ipadala ang key sa network gamit ang `http://` na walang encryption.
2. Kung buong `/data` ang laman ng nawalang kopya, palitan ang mga password ng iyong mga account sa provider. Magkasamang nagde-decrypt ng bawat naka-save na credential ang `.fernet_key` at `cashpilot.db`.

Kung sa kalaunan ay magre-restore ka ng backup na kinuha bago ang rotation, huwag isama ang `.secret_key` nito ([Pag-backup at pag-restore](backup-restore.md#restore)), o mag-rotate at mag-restart muli. Kung hindi, babalik ang lumang key. Ibinabalik din ng na-restore na database ang mga account at password na hawak nito, kaya ulitin ang pagsusuri sa mga account at anumang pag-reset ng password.

**Kung hindi magsimula ang container ng UI**, patakbuhin ang command mula sa parehong image laban sa parehong data. Hanapin muna ang host folder na may hawak ng `/data` ng UI. Gumagana ito para sa nakahintong container, at para sa named volume pati sa bind mount (Unraid, CasaOS, Runtipi):

```bash
docker inspect -f '{{range .Mounts}}{{if eq .Destination "/data"}}{{.Source}}{{end}}{{end}}' cashpilot-ui
```

Pagkatapos, i-mount ang folder na iyon at gamitin ang image tag na pinapatakbo mo:

```bash
docker run --rm -v "<folder>:/data" --entrypoint python drumsergio/cashpilot:<same tag> -m app.users list
```

Tingnan kung ipinapakita ng listahan ang iyong mga account, pagkatapos patakbuhin ang parehong linya na may `reset-password alice` kapalit ng `list`.

Ang path na walang database ay nagbibigay ng error na "no database", at walang ginagawa o binabago ang command doon. Maaari pa ring mag-iwan ang Docker ng walang lamang folder o volume na may ganoong pangalan; alisin ito.

**Huwag** burahin ang data volume: binubura niyon ang `/data/.fernet_key` at kasama nito ang bawat naka-save na credential. **Huwag** ding magbura ng mga row mula sa table na `users`.

**Paano ko ganap na aalisin ang CashPilotClub?**

Inaalis lang ng `docker compose down -v` ang sariling mga container ng CashPilotClub. Patuloy na tumatakbo ang mga serbisyong na-deploy nito, at nananatili ang kanilang data, ang nabakurang network at isang firewall table. Inaalis ng [Ganap na pag-alis ng CashPilotClub](uninstall.md) ang lahat ng iyon, sinasabi kung ano ang tuluyang mawawala, at ipinapakita kung paano tiyaking walang natira.

**Paano naman ang seguridad?**

Bawat serbisyong dine-deploy ng CashPilotClub ay tumatakbo sa sarili nitong container na tinanggalan ng bawat Linux capability (may ilang serbisyong nagbabalik lang ng mga idinedeklara nila) at may nakatakdang `--security-opt no-new-privileges`, kaya hindi makakakuha ng pribilehiyo ang isang proseso sa loob. Hindi nakikita ng mga container ang filesystem ng iyong host lampas sa mga volume na idinedeklara ng serbisyo. Sa bagong Docker install, binabakuran din sila ng worker palayo sa iyong LAN, sa host, sa iyong tailnet at sa cloud metadata, kaya naaabot nila ang internet at walang lokal ([Isolation ng network](isolation.md)). Sa Podman, hindi available ang bakod: tumatakbo ang mga earner app sa default na network ng Podman, na nakakaabot sa iyong LAN, at sinasabi iyon ng pahinang **Fleet** (Fleet) (inililista ng [Isolation ng network](isolation.md) ang mga opsyon). Ang install na na-upgrade mula sa release bago ang 1.70 ay nananatiling may mga earner app sa default na bridge ng Docker, na nakakaabot sa iyong LAN, hanggang i-click mo ang **Turn on isolation** (I-on ang isolation) sa pahinang **Fleet** (Fleet). Mula 2.0.7, tumatakbo na rin ang Mysterium sa likod ng bakod; ang node na na-deploy hanggang 2.0.6 ay nananatili sa network ng host hanggang i-redeploy mo ito ([Paglipat ng iyong Mysterium node sa likod ng bakod](mysterium-fence.md)). Ang [Pagprotekta sa iyong home network](home-network-security.md) ang tumatalakay sa paglalagay ng firewall sa sarili mong bridge sa halip. Naka-encrypt habang naka-imbak ang mga credential ng serbisyo gamit ang Fernet symmetric encryption. Walang access sa Docker ang UI. Sa mga kasamang compose file, hindi kailanman binibigyan ang worker ng hilaw na Docker socket: naaabot nito ang Docker sa pamamagitan ng `cashpilot-socket-proxy`, na tumatanggi sa mga privileged container at sa pag-bind ng `/` o ng socket (maliban kung ilalagay mo ang isa sa mga ito, o isang folder sa itaas ng socket, sa `CASHPILOT_PROXY_BIND_MOUNTS` o `CASHPILOT_COMPOSE_DIR`: tinatanggap iyon ng proxy nang walang tanong), at nililimitahan ang worker sa mga container, volume at network na may owner label nito ([mga default sa seguridad](security-defaults.md)). Ang TrueNAS app, ang Cosmos listing, at ang Unraid worker na na-install bago ang proxy template, ay nagma-mount pa rin ng hilaw na socket sa worker, na katumbas ng root sa host ([mga app store](app-stores.md)).

Gayunpaman, walang setup na hindi tinatablan. Nagpapatakbo ka pa rin ng third-party na software na nagruruta ng panlabas na traffic sa iyong network. Malaki ang ibinabawas ng isolation ng Docker sa attack surface kumpara sa direktang pagpapatakbo ng mga serbisyong ito sa iyong host, pero hindi nito inaalis ang lahat ng panganib. Inirerekomenda naming patakbuhin ang CashPilotClub sa isang nakalaang makina o VLAN, panatilihing updated ang Docker at ang OS ng iyong host, at suriin ang open-source na code ng anumang serbisyo bago ito i-deploy.

**Ano ang nangyayari kapag nag-crash ang container ng isang serbisyo?**

Patuloy na binabantayan ng CashPilotClub ang kalusugan ng mga container. Kapag hindi inaasahang lumabas ang container ng isang serbisyo, awtomatiko itong nire-restart. Ipinapakita ng dashboard ang uptime at status ng kalusugan para sa bawat tumatakbong serbisyo.

**Hindi magsimula ang aking Mysterium node pagkatapos ng redeploy. Bakit?**

Ang pinakakaraniwang dahilan ay isang port sa UDP range nito na hawak na ng ibang program sa host. Kailangang i-reserve ng Docker ang bawat port sa range, kaya napipigilan ng isang abalang port ang pagsisimula. Ipinapaliwanag ng [Pagpili ng UDP port range](mysterium-fence.md#choosing-the-udp-port-range) kung paano pumili ng range na nananatiling bakante.

**Tumatakbo ang aking proxied copy pero walang kinikita. Bakit?**

Maaaring tumanggi ang proxy na kumonekta sa mga server ng earner app na iyon, o pinapayagan lang ang mga port 80 at 443. Sinusuri lang ng **Test** (Subukan) ng CashPilotClub kung naaabot ng proxy ang internet. Ipinapakita ng [Subukan ang mga server ng earner app sa pamamagitan ng proxy](proxies.md#probe-an-earners-servers-through-the-proxy) kung paano tingnan ang sariling host at port ng earner app.

**Aling mga serbisyo ang mabigat, at saan dapat tumakbo ang mga ito?**

Ang mga storage node, relay at VPN exit, at ang GPU na trabaho ang pinakamalakas gumamit. Inililista sila ng [Pagba-budget sa isang maliit na makina](fleet.md#budgeting-a-small-box) at ipinapakita kung paano sukatin ang bawat container bago ka magpasya.

<a id="worker-lost-docker"></a>

### Nawalan ng Docker ang worker pagkatapos ng update ng Docker { #the-worker-lost-docker-after-a-docker-update }

**Ang nakikita mo.** Nananatiling online ang worker sa pahinang **Fleet** (Fleet), pero hindi kayang simulan, ihinto o i-update ng CashPilotClub ang mga container nito. Ipinapakita ng pahinang **Fleet** (Fleet) ang **Docker unreachable** (Hindi maabot ang Docker) sa tabi ng worker. Pagkalipas ng 10 minuto, pumapalya ang healthcheck ng worker (ipinapakita ng `docker ps` ang worker bilang `unhealthy`). Pagkalipas ng 30 minuto, sinasabi ng bell at ng iyong mga notification na hindi maabot ng worker ang Docker. Ipinapakita ng `docker logs cashpilot-socket-proxy` ang `upstream Docker socket unreachable`, at sa kasalukuyang compose file, ipinapakita ng `docker ps` ang proxy bilang `unhealthy` sa loob ng mga 3 minuto. Patuloy na tumatakbo ang iyong mga earner app.

**Dahilan.** Bina-bind ng mga kasamang compose file ang socket file na `/var/run/docker.sock` sa `cashpilot-socket-proxy`. Hawak ng file bind ang iisang file na iyon. Nire-restart ng update ng Docker (halimbawa, ang `unattended-upgrades` na nag-i-install ng bagong `docker-ce`) ang Docker, at gumagawa ang Docker ng bagong socket file sa parehong path. Kapag naka-on ang live-restore ng Docker, patuloy na tumatakbo ang proxy sa restart na iyon at hawak pa rin ang lumang file. Walang sumasagot sa lumang file.

**Mabilis na ayos.** Sa makinang iyon, i-restart ang proxy:

```bash
docker restart cashpilot-socket-proxy
```

Bina-bind ng restart ang bagong socket, at muling nahahanap ng worker ang Docker sa susunod nitong heartbeat. Hindi mo kailangang i-restart ang worker. Sa Unraid, i-restart ang container na `cashpilot-socket-proxy` sa parehong paraan. Sa TrueNAS, sa Cosmos, at sa Unraid worker na na-install bago ang proxy template, ang worker mismo ang may hawak ng socket, kaya i-restart ang worker.

**Pangmatagalang ayos.** I-bind ang folder ng socket, hindi ang socket file. Agad na ipinapakita ng folder bind ang pinalitang socket. Sa serbisyong `cashpilot-socket-proxy` ng iyong compose file, palitan ang linyang `- /var/run/docker.sock:/var/run/docker.sock:ro` ng bind sa ibaba, at idagdag ang linyang `SOCKGUARD_UPSTREAM_SOCKET` sa `environment` nito:

```yaml
    volumes:
      - type: bind
        source: /var/run
        target: /host-run
        read_only: true
        bind:
          recursive: disabled
      - cashpilot_docker_api:/run/cashpilot-docker
    environment:
      # Keep any existing CASHPILOT_* variables, and add this one:
      - SOCKGUARD_UPSTREAM_SOCKET=/host-run/docker.sock
```

Pagkatapos, patakbuhin ang `docker compose up -d`. Gumagana rin ang parehong pagbabago sa `docker-compose.worker.yml` (binabasa lang ng Compose ang file na iyon kapag pinangalanan mo ito gamit ang `docker compose -f docker-compose.worker.yml up -d`, maliban kung pinangalanan na ito ng `COMPOSE_FILE`).

- Kailangan ang `recursive: disabled`. May hawak na ibang mount ang `/var/run`, halimbawa ang mga network namespace ng Docker sa ilalim ng `/run/docker/netns` at `/run/user/...`. Dinadala ng recursive bind ang lahat ng iyon sa proxy. Ang folder lang mismo ang ipinapakita ng non-recursive bind.
- Tahasang pinapayagan ng `cashpilot-socket-proxy` ang `SOCKGUARD_UPSTREAM_SOCKET`, at itinuturo nito ang proxy sa bagong path nang hindi binabago ang nakapaloob na policy o ang digest nito. Kung wala ang variable, hindi nagsisimula ang proxy (`upstream socket not found (/var/run/docker.sock)`).
- Ibinibigay ng folder bind sa proxy ang bawat socket sa `/var/run`, hindi lang ang sa Docker. Sa karaniwang server, kasama roon ang sariling socket ng systemd, ang D-Bus, at ang mga socket ng mga tool gaya ng Tailscale o snapd. Hindi napipigilan ng `read_only` ang isang program na kumonekta sa isang socket, at tumatakbo ang proxy bilang root. Nagbibigay na ng root sa host ang access sa Docker socket, kaya kaunti lang ang madadagdag sa isang na-compromise na proxy na wala pa rito. Kung gusto mong ang Docker socket lang ang hawak ng proxy, panatilihin ang file bind at i-restart ang proxy pagkatapos ng update ng Docker: sasabihin sa iyo ng alerto sa itaas kung kailan.
- Kailangan nito ang Docker Compose 2.30.0 o mas bago. Tinatanggihan ng mas lumang release ang buong file nang may `Additional property recursive is not allowed`. Patakbuhin ang `docker compose version` para tingnan. Compose 2.26.1 ang naka-package sa Debian 13, kaya sa Debian, i-install ang Compose mula sa sariling repository ng Docker. Gumagamit ang in-app update ng sarili nitong Compose 2.33, kaya nababasa nito ang binagong file.
- Sa Linux lang ito gumagana. Sa Docker Desktop sa macOS at Windows, ang `/var/run/docker.sock` lang ang naka-map sa virtual machine nito. Doon, ang `/var/run` ay isang folder sa iyong Mac o PC, na walang Docker socket.
- Sa rootless Docker, nasa `/run/user/<your uid>` ang socket, na hiwalay na mount. Gamitin ang folder na iyon bilang `source`.
- Sa Podman, panatilihin ang file bind. Hindi pa namin nasusubukan doon ang folder bind.

Pinapanatili ng mga kasamang file ang file bind, dahil kailangan ng folder bind ang Compose 2.30 at Linux, at sinusuportahan din ng CashPilotClub ang mas lumang release ng Compose at ang Docker Desktop. Wala sa mas bagong compose file na dina-download mo ang iyong pagbabago, kaya gawin itong muli pagkatapos mong palitan ang file.
