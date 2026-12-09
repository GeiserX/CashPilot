---
source_hash: d6cbae817f72
---
# MystNodes { #mystnodes }

> **Categorie:** Bandbreedte delen | **Status:** Actief
>
> **Website:** [mystnodes.com](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE)
>
> <small>Doorverwijzingslink: de onderhouder van CashPilotClub kan er een commissie mee verdienen.</small>

## Beschrijving { #description }

MystNodes (Mysterium Network) is een gedecentraliseerd VPN- en proxynetwerk dat op blockchaintechnologie is gebouwd. Je verdient MYST-tokens door een node te draaien die gebruikers VPN-, proxy- en datascrapingdiensten levert. Vereist de capabilities NET_ADMIN, SETUID en SETGID en een TUN-apparaat, die hij binnen zijn eigen netwerknamespace op de afgeschermde verdien-app-bridge gebruikt. Heeft een ingebouwde web-UI voor nodebeheer. Werkt op zowel residentiële als VPS-verbindingen, maar de doorverwijzingsbonus wordt alleen uitbetaald voor nodes op een residentieel IP-adres.

## Geschatte inkomsten { #earning-estimates }

| Kenmerk | Waarde |
|--------|-------|
| Maandelijks bereik | $0 - $10 (schatting) |
| Per | apparaat |
| Minimale uitbetaling | 5 MYST |
| Uitbetalingsfrequentie | Automatische on-chain afwikkeling telkens wanneer een node 5 MYST aan openstaande tegoeden heeft |
| Uitbetalingsmethoden | Crypto |

> Inkomsten in MYST-tokens. Residentiële IP-adressen leveren aanzienlijk meer op. Node-WebUI op poort 4449 voor beheer, alleen gepubliceerd op de machine waarop hij draait (127.0.0.1); open vanaf een andere machine eerst een SSH-tunnel (`ssh -L 4449:127.0.0.1:4449 <host>`, ga daarna in je browser naar `http://127.0.0.1:4449`), of zet er een reverse proxy voor (zie **WebUI-adres** hieronder). VPS toegestaan. Belangrijk: stel na de eerste keer draaien de wallet van de begunstigde (settlementwallet) via de WebUI of CLI van de node zo in dat die overeenkomt met je mystnodes.com-account -- dit koppelt on-chain inkomsten aan je clouddashboard.

> **Eén node per openbaar IP-adres.** Mysterium handhaaft strikt één actieve node per openbaar IP-adres. Extra nodes op hetzelfde IP-adres worden als offline weergegeven en verdienen niets. Draai niet op een telefoon als er al een Docker-node op hetzelfde netwerk draait. Gebruik aparte openbare IP-adressen (bijvoorbeeld dual WAN of verschillende locaties) voor extra nodes. De vloot waarschuwt voordat een tweede node wordt uitgerold achter een adres dat er al een heeft.

> **Poortdoorschakeling aanbevolen.** Schakel het UDP-bereik van de node door om de inkomsten te maximaliseren; zie **Poortdoorschakeling** hieronder. Zonder doorschakeling kunnen veel VPN- en proxysessies geen verbinding maken, wat de inkomsten verlaagt. De node draait op de afgeschermde bridge van CashPilotClub, of op je eigen netwerk (`CASHPILOT_CONTAINER_NETWORK`), waar je zelf voor de firewallregels moet zorgen (zie [Isolatie](../isolation.md)), met de capabilities `NET_ADMIN`, `SETUID` en `SETGID`.

## Uitbetalen { #cashing-out }

Er is geen knop om op te drukken. Elke node wikkelt zelf op Polygon af zodra hij 5 MYST aan openstaande tegoeden heeft, en ongeveer 21% gaat op aan kosten (de Hermes-kosten van 20% plus een kleine transactiekost), dus ongeveer 3,9 MYST bereikt de wallet van de begunstigde per afwikkeling. De TequilAPI van elke node vermeldt zijn afwikkelingen op /transactor/settle/history. Het cijfer "total earnings" op MystNodes dekt alleen de laatste 30 dagen; het is geen saldo en geen levensduurtotaal. Bonus-MYST uit het beloningsprogramma van MystNodes wordt niet vanzelf afgewikkeld: claim het op de pagina **Rewards** (Beloningen), volgens het helpcentrum van MystNodes binnen 30 dagen na uitreiking.

## Vereisten { #requirements }

| Vereiste | Waarde |
|-------------|-------|
| Residentieel IP-adres | Nee |
| Minimale bandbreedte | Geen |
| GPU vereist | Nee |
| Minimale opslag | Geen |
| Ondersteunde platforms | Docker, Windows, Macos, Linux, Android, Browserextensie |

## Installatie-instructies { #setup-instructions }

### 1. Maak een account { #1-create-an-account }

Meld je aan bij [MystNodes](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE).

<small>Doorverwijzingslink: de onderhouder van CashPilotClub kan er een commissie mee verdienen.</small>

### 2. Haal je inloggegevens op { #2-get-your-credentials }

De node zelf heeft geen inloggegevens nodig en beide instellingen hebben standaardwaarden. CashPilotClub logt in bij MystNodes met het e-mailadres en wachtwoord van je account, onder **Settings → Earnings collection** (Instellingen → Inkomsten verzamelen); het saldo en levensduurtotaal komen van de node zelf, die de worker uitleest.

### 3. Rol uit met CashPilotClub { #3-deploy-with-cashpilot }

Open in de web-UI van CashPilotClub **Catalog** (Catalogus) en klik op **Add** (Toevoegen) in de **MystNodes**-rij, of klik op **+ Add service** (+ Dienst toevoegen) in de bovenbalk en kies hem daar. Beide velden hebben werkende standaardwaarden, dus je kunt meteen op **Deploy MystNodes** (MystNodes uitrollen) klikken.

## Docker-configuratie { #docker-configuration }

- **Image:** `mysteriumnetwork/myst`
- **Platforms:** linux/amd64, linux/arm64, linux/arm/v7

### Omgevingsvariabelen { #environment-variables }

| Variabele | Standaard | Werking |
|---|---|---|
| `UI_ADDRESS` | `127.0.0.1` | De hostadressen waarop de WebUI van de node (poort 4449) wordt gepubliceerd. Door komma's gescheiden, zonder spaties. |
| `UDP_PORTS` | `23000:23029` | De UDP-poorten die de node voor sessies gebruikt, als `start:end`. Schakel hetzelfde bereik door. Houd het onder 32768 (zie *Poortdoorschakeling*). Om na een wijziging terug te gaan naar de standaard, verwijder je de dienst van die machine (zijn datavolume blijft behouden) en rol je opnieuw uit. |

### Poortdoorschakeling { #port-forwarding }

Elke sessie probeert eerst de node rechtstreeks op zijn UDP-bereik te bereiken en valt
terug op hole punching wanneer dat niet lukt; veel kopers slagen daar niet in. De node gebruikt
alleen het bereik in `UDP_PORTS` (standaard `23000:23029`), dus schakel precies dat
bereik door. Maak één regel op je router:

| Veld | Waarde |
|---|---|
| Protocol | UDP |
| Externe poorten | 23000-23029 (jouw `UDP_PORTS`) |
| Interne poorten | dezelfde, 23000-23029 |
| Intern IP-adres | het LAN-adres van de machine waarop de node draait |

Lees voordat je een bereik kiest,
[Het UDP-poortbereik kiezen](../mysterium-fence.md#choosing-the-udp-port-range):
één poort daarvan die door een ander programma wordt bezet, verhindert dat de node start, en een
bereik binnen het ephemeral poortbereik van Linux kan willekeurig worden ingenomen. Heb je een
node uitgerold met versie 2.0.6 of ouder? Volg dan
[Je Mysterium-node achter de afscherming zetten](../mysterium-fence.md).

Geef die machine een vast LAN-adres (een DHCP-reservering), anders wijst de regel na een
wijziging van de lease naar de verkeerde host. UPnP werkt niet: de node zit achter
de LAN-afscherming, die de router blokkeert, dus hij kan de router niet om een
doorschakeling vragen. Schakel het bereik handmatig door. DMZ is een laatste redmiddel. Een
router-DMZ stuurt al het overige inkomende verkeer naar de host van de node, waardoor andere diensten
op die machine aan het internet kunnen worden blootgesteld. Gebruik DMZ alleen op een speciale host
zonder andere luisterende diensten of met een hostfirewall die inkomend verkeer buiten
het UDP-bereik van de node blokkeert.

De node draait op de afgeschermde bridge van CashPilotClub en de worker publiceert het bereik
1:1 op de machine (`23000/udp` naar `23000/udp`, enzovoort), dus de doorschakeling op
de router is dezelfde als toen de node het netwerk van de host deelde.

Houd het bereik onder 32768. Poorten 32768 tot en met 60999 vormen het ephemeral bereik van Linux: elk programma op de machine (een DNS-opzoeking, een gameclient, een browser) kan er tijdelijk een bezetten. Op het netwerk van de host sloeg de node een bezette poort gewoon over, maar Docker publiceert het bereik als geheel, dus één bezette poort laat de start van de node mislukken. De worker zet daarna de vorige node terug en zegt welke poort bezet was.

Elke sessie gebruikt ongeveer twee poorten, dus de standaard 30 poorten kunnen ongeveer 15
sessies tegelijk verwerken, meer dan een thuisnode krijgt. Een bereik van 20 tot 30 poorten is
voldoende. Een breder bereik kost meer en lost niets op. Met de standaard userland-proxy van Docker
kost elke gepubliceerde poort ongeveer 2,5 MB geheugen (Docker start twee kleine proxyprocessen
per poort; voor 101 poorten is ongeveer 250 MB gemeten); met `"userland-proxy": false` zijn die
processen er niet. Hoe dan ook duren het starten en verwijderen van de node langer naarmate er
meer poorten zijn: 101 poorten duurden 3,7 s om te starten en 7,1 s om te verwijderen,
300 duurden 11,7 s en 19,2 s, 1.000 duurden 51 s en 84 s. CashPilotClub accepteert
een bereik van maximaal 300 poorten. Een node die al met een groter bereik draait, blijft draaien,
en opnieuw uitrollen wordt geweigerd totdat het bereik is verkleind. Een node waarvan alle sessies
mislukken, heeft niet te weinig poorten; zie
[Routers die UDP-bronpoorten herschrijven](#routers-that-rewrite-udp-source-ports).
De standaard was `56000:56100` tot en met
2.0.6 en `56000:56029` in 2.0.7 en 2.1.0, beide binnen het ephemeral bereik. Een node behoudt
bij opnieuw uitrollen het vastgelegde bereik dat hij heeft, tenzij dat bereik breder is dan
300 poorten. Om het te verplaatsen, stel je `UDP_PORTS` in op een
vrij bereik onder 32768 dat niet de standaard is, zoals `23100:23129`, pas je
de doorschakeling op de router daaraan aan en rol je opnieuw uit. Een waarde die gelijk is aan de
standaard wordt gelezen als een veld dat ongewijzigd is gelaten, dus het vastgelegde bereik blijft
dan behouden. Om de standaard zelf te gebruiken, verwijder je de dienst van die machine (zijn
datavolume blijft behouden) en rol je opnieuw uit.

Of behoud het vastgelegde bereik en reserveer het op de host, zodat de kernel zijn poorten niet
meer aan andere programma's uitdeelt, en rol daarna opnieuw uit zonder de router aan te passen. Voor
`56000:56100` lees je op de machine waarop de node draait eerst
`sysctl net.ipv4.ip_local_reserved_ports`: als hij al bereiken vermeldt, voeg
`56000-56100` daar dan aan toe, door komma's gescheiden, en gebruik die hele lijst in beide
commando's hieronder, anders laat het eerste de bestaande reserveringen vallen.

```bash
sudo sysctl -w net.ipv4.ip_local_reserved_ports=56000-56100
echo 'net.ipv4.ip_local_reserved_ports = 56000-56100' | sudo tee /etc/sysctl.d/90-mysterium-ports.conf
```

Het bestand onder `/etc/sysctl.d/` bewaart dit na een herstart. Een reservering verhindert alleen
dat de kernel die poorten zelf uitdeelt: een programma op de machine dat er een op nummer bindt,
neemt die nog steeds in, en de start van de node mislukt zoals voorheen. De worker kan de instelling
van de host niet lezen (hij draait op zijn eigen netwerk, dat zijn eigen kopie heeft), dus de
vlootwaarschuwing over het bereik blijft nadat je het hebt gereserveerd; rol toch opnieuw uit zodra
het bereik is gereserveerd.

**Een ander sysctl-bestand kan de reservering bij het opstarten ongedaan maken.** De bestanden worden
op volgorde gelezen en het laatste bestand dat `net.ipv4.ip_local_reserved_ports` instelt, wint. Als een
bestand dat later komt in de sorteervolgorde, zoals `99-something.conf`, het ook voor een ander
programma instelt, is je reservering na de volgende herstart verdwenen zonder melding. Zoek elk
bestand dat het instelt:

```bash
# The file names are the "# /path" header lines; systemd-sysctl is usually not on PATH
# (older Debian without a merged /usr: /lib/systemd/systemd-sysctl)
/usr/lib/systemd/systemd-sysctl --cat-config | grep -E '^# /|reserved_ports'
# without systemd, as root so no file is skipped:
sudo grep -Rn reserved_ports /etc/sysctl.conf /etc/sysctl.d/ /run/sysctl.d/ \
  /usr/local/lib/sysctl.d/ /usr/lib/sysctl.d/ /lib/sysctl.d/ 2>/dev/null
```

In de uitvoer van het eerste commando hoort de regel `reserved_ports` bij de kop direct erboven.

Zet de hele gecombineerde lijst in één bestand, maak de regel in elk ander bestand dat hem instelt
tot commentaar en lees `sysctl net.ipv4.ip_local_reserved_ports` na de volgende herstart opnieuw uit.
Als het andere bestand bij een pakket of een tool hoort die het herschrijft, blijft je wijziging
niet behouden: geef je bestand dan een naam die later in de sorteervolgorde komt, zodat de
gecombineerde lijst als laatste wordt gelezen. Met `systemd-sysctl` (het eerste commando hierboven)
wint het laatste bestand in zijn uitvoer; hij leest `/etc/sysctl.conf` alleen via een
`99-sysctl.conf`-link, dus een bestand met een naam die daarachter sorteert, zoals
`zz-mysterium.conf`, heeft nog steeds voorrang. Met `sysctl --system` en zonder systemd wordt
`/etc/sysctl.conf` na elke map gelezen en geen enkele bestandsnaam komt daarachter: als de andere
instelling daar staat, zet de gecombineerde lijst dan op die regel. Als een tool `/etc/sysctl.conf`
zelf herschrijft, stel de gecombineerde lijst dan in via de eigen instellingen van die tool, anders
laat de volgende keer herschrijven je reservering vallen.

**Een eigen firewall in `DOCKER-USER` kan de sessies blokkeren.** Zodra de node op de bridge van
CashPilotClub staat, worden pakketten van klanten naar zijn UDP-bereik naar een container doorgestuurd
en niet meer aan de host zelf afgeleverd. Ze passeren de `DOCKER-USER`-chain van Docker. Als die van
jou eindigt met een regel die alles van internet blokkeert, zoals `-i <wan interface> -j DROP`, wordt
elke sessie naar het doorgeschakelde bereik daar tegengehouden. Voeg direct boven die drop een regel
toe met je eigen interface en bereik, en onder eventuele weigeringsregels die je al hebt, zodat die
van kracht blijven. De regel geeft het pakket terug aan de eigen regels van Docker in plaats van het
te accepteren, dus het filter van Docker voor niet-gepubliceerde poorten blijft gelden. Zoek de positie
van de drop met `sudo iptables -L DOCKER-USER --line-numbers` en voeg op dat nummer in. `cp-isolated`
is de bridge die CashPilotClub maakt; gebruik op een eigen netwerk (`CASHPILOT_CONTAINER_NETWORK`)
de bridge van dat netwerk:

```bash
sudo iptables -I DOCKER-USER <drop's line number> -i <wan interface> -o cp-isolated -p udp --dport <start>:<end> \
  -m conntrack --ctstate DNAT --ctorigdstport <start>:<end> -j RETURN
```

Docker heeft de bestemming al herschreven wanneer een pakket deze chain bereikt, dus alleen `--dport`
zou ook overeenkomen met een andere container die een andere hostpoort op een poort in dit bereik
mapt. De `--ctorigdstport`-match controleert ook de poort waarnaar het pakket werd verzonden, en
`--ctstate DNAT` controleert of Docker die heeft herschreven, wat alleen bij een gepubliceerde poort
gebeurt. De node publiceert zijn bereik 1:1 en houdt die hostpoorten vast, dus alleen zijn eigen
sessies komen overeen.

Sla de regel vervolgens op in het bestand waaruit je systeem de regels bij het opstarten laadt (bijvoorbeeld
`/etc/iptables/rules.v4` met `netfilter-persistent`), in dezelfde volgorde, anders is hij na een
herstart verdwenen. Vergelijk het opgeslagen bestand met de actieve chain (`sudo iptables -S DOCKER-USER`),
want ze kunnen uit elkaar lopen, en controleer de actieve chain na de volgende herstart opnieuw.

De eigen controle van de node bevestigt het. Noteer direct na de wijziging het tijdstip, wacht op een
nieuwe sessie en lees daarna alleen het logboek vanaf dat tijdstip, zodat een oudere geslaagde sessie
niet als antwoord kan dienen:

```bash
T=$(date -u +%Y-%m-%dT%H:%M:%SZ)   # right after the change
# ...after a new session:
docker logs --since "$T" cashpilot-mysterium 2>&1 | grep -E 'are reachable|Failed to check manual ports'
```

Hij moet `All ports [...] are reachable` tonen. Die regel geldt voor de poorten tussen zijn vierkante
haken, dus vergelijk die met je bereik.

**Controleer het.** Voer dit na enkele sessies uit op de machine waarop de node draait:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -o 'Method:[a-z]* Success:[a-z]*' | sort | uniq -c
```

`Method:manual Success:true` betekent dat pakketten van kopers de node via de doorschakeling bereiken.
Het bewijst niet dat de sessies werken: daarvoor moeten de antwoorden van de node ook vertrekken vanaf
de poorten die hij heeft geadverteerd, en een router die UDP-bronpoorten herschrijft, verstoort dat
terwijl deze regel `true` blijft (zie
[Routers die UDP-bronpoorten herschrijven](#routers-that-rewrite-udp-source-ports)).
Alleen regels `Method:manual Success:false`, elk gevolgd door `Method:holepunching`, betekenen dat de
doorschakeling niet werkt. De `/nat/type` van de node blijft `prcone` melden, of doorschakeling nu werkt
of niet, dus ga daar niet op af.

CashPilotClub controleert dit ook elke 30 minuten. Wanneer een node in de afgelopen 6 uur minstens vijf
mislukte directe verbindingen heeft gehad en geen enkele geslaagde, vermeldt het dashboard hem onder
**Needs fixing** (Moet worden hersteld) met het bereik en adres die moeten worden doorgeschakeld. Het
item verdwijnt vanzelf zodra een sessie rechtstreeks verbinding maakt. Een node zonder sessies wordt
niet gemarkeerd. Het dashboard vernieuwt zijn lijst elk uur of wanneer je het opent.

In dezelfde ronde van 30 minuten vraagt de worker de node zelf ook alleen-lezen naar de monitoringstatus
van Mysterium en de vijf laatst voltooide sessies. Hij vermeldt de node onder **Needs fixing** wanneer
de monitoringstatus `failed` is en wanneer die vijf sessies elk na ongeveer een minuut eindigden zonder
gegevens te hebben vervoerd. Zodra een ontbrekend `/dev/net/tun` of `SETUID`/`SETGID` is uitgesloten,
wijzen beide op het probleem in het volgende onderdeel.

### Routers die UDP-bronpoorten herschrijven { #routers-that-rewrite-udp-source-ports }

**Symptoom.** De node is online, zijn poortcontrole zegt `All ports [...] are reachable` en het logboek
toont `Method:manual Success:true`, maar hij verdient niets. Elke sessie eindigt na ongeveer 60 seconden
met 0 bytes in beide richtingen:

```bash
docker exec cashpilot-mysterium wget -qO- \
  'http://127.0.0.1:4050/sessions?direction=Provided&status=Completed&page_size=10' \
  | grep -o '"duration":[0-9]*,"bytes_received":[0-9]*,"bytes_sent":[0-9]*'
```

`/node/monitoring-status` antwoordt `{"status":"failed"}`,
`/node/monitoring-agent-statuses` toont `connect_fail` zonder
`tun_device_problem`, de STUN-controle van de node logt `NATType:restricted` waar een goed werkende
node `full` geeft (`docker logs cashpilot-mysterium 2>&1 | grep -o 'NATType:[a-z]*' | sort | uniq -c`),
en de discovery van Mysterium biedt de node niet meer aan de meeste kopers aan. Een ontbrekend
`SETUID`/`SETGID` of `/dev/net/tun` ziet er vrijwel hetzelfde uit; sluit die eerst uit met
[het onderdeel hieronder](#running-but-not-earning-monitoring-failed-quality-0).

**Oorzaak.** De router voor de machine gebruikt een adresafhankelijke mapping die na inkomend verkeer
wordt ingeschakeld. Zolang er op een externe poort P niets is binnengekomen, behouden uitgaande stromen
vanaf P hun nummer. Zodra een pakket van buitenaf op P aankomt, verlaat elke latere uitgaande stroom
van P naar een ander adres met een herschreven bronpoort. Het gebeurt ongeacht of het pakket iets
bereikt: poorten die door de firewall van de host worden geblokkeerd, zijn ook getroffen.

Elke Mysterium-sessie doet precies dat. Voor een sessie laat de poortcontrole van de node een echoserver
een pakket naar de sessiepoort sturen, waardoor die poort nu is gemarkeerd. De node antwoordt de koper
vervolgens vanaf die poort, de router herschrijft de bronpoort van het antwoord en de client van de
koper laat het vallen, omdat het van een poort kwam die de node nooit heeft aangeboden. De sessie wordt
opgezet, vervoert nooit een byte en loopt door een time-out af. Inkomend verkeer werkt de hele tijd, dus
elke controle die alleen inkomend verkeer test, slaagt. Een breder `UDP_PORTS`-bereik helpt niet: elke
sessie markeert zijn eigen poort voordat hij die gebruikt.

Sommige van deze kastjes (vaak een glasvezelkastje van de ISP met ingebouwde router) reserveren uitgaande
UDP-poorten ook in paren: wanneer ze poort P mappen, houden ze P XOR 1 vast (23000 en 23001, 23002 en
23003), en een latere stroom vanaf de partnerpoort vertrekt met een willekeurige poort. Dat gebeurt echt,
maar is van ondergeschikt belang. Op zichzelf herschreef het slechts een paar procent van de poorten,
en bijna geen in een breed bereik.

**Bevestig het.** De doorslaggevende test is om vanaf een ander netwerk één pakket naar een poort te
sturen en daarna een publieke STUN-server te vragen welke poort hij ziet voor een uitgaande stroom vanaf
diezelfde poort. Je hebt een tweede machine buiten je thuisnetwerk nodig (een telefoonhotspot, een VPS
of de aansluiting van iemand anders) en enkele minuten met de node gestopt, omdat de node elke poort in
`UDP_PORTS` vasthoudt. CashPilotClub levert een klein script voor het STUN-deel, zonder andere
afhankelijkheden dan Python 3:
[`scripts/stun_port_pair.py`](https://github.com/GeiserX/CashPilot/blob/main/scripts/stun_port_pair.py).
Voer het uit op een Linux-host met Docker Engine: Docker Desktop (macOS, Windows) plaatst zijn eigen NAT
voor elke container, die elke poort herschrijft ongeacht wat de router doet.

1. Haal op de machine van de node eerst het script en de image op, zodat er niets hoeft te worden
   gedownload terwijl de toestand van de router vers is:

    ```bash
    curl -fsSLo /tmp/stun_port_pair.py \
      https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
    docker pull python:3.15.2-alpine
    ```

2. Kies twee oneven poorten in `UDP_PORTS`, bijvoorbeeld `23011` en `23021`, en stop de
   node met **Stop** op het dashboard van CashPilotClub. Een gewone `docker stop` wordt niet vastgelegd
   als een stop die je bedoelde, dus de worker kan de node midden in de test opnieuw starten. Kies oneven
   poorten, omdat het script eerst de oneven poort van elk paar test: zijn even partner komt als tweede
   aan de beurt, en het paareffect hieronder kan die zonder pakket van buitenaf herschrijven.
3. Stuur vanaf de externe machine één pakket naar `23021` op je openbare adres (en niets naar `23011`):
   `echo x | nc -u -w1 <your public IP> 23021`.
   `nc` kan niet zeggen of het pakket is aangekomen. Kijk op de machine van de node mee terwijl je het
   verstuurt om zeker te zijn: `sudo tcpdump -ni any -c 1 udp port 23021`. Als er niets verschijnt,
   ging het pakket naar het verkeerde adres of dekt de doorschakeling die poort niet, en twee poorten
   die beide `kept` teruggeven, bewijzen niets.
4. Voer het script binnen een minuut op de machine van de node voor beide paren uit op het netwerk van
   de host:

    ```bash
    docker run --rm --network host -v /tmp/stun_port_pair.py:/t.py:ro \
      python:3.15.2-alpine sh -c 'python /t.py --start 23010 --pairs 1; python /t.py --start 23020 --pairs 1'
    ```

5. Start de node opnieuw met **Start** op het dashboard.

Lees alleen de twee oneven poorten af. Op een router met deze mapping geeft `23021` `REWRITTEN` terug
en `23011` `kept`. Op een goed werkende router behouden beide hun nummer. Als `23011` ook wordt
herschreven, herhaal dan stap 2 tot en met 5 met twee andere oneven poorten: zet de nieuwe poort in de
`nc`- en `tcpdump`-commando's van stap 3 en geef elke `--start` in stap 4 het even nummer direct onder
een van je twee poorten. Hetzelfde geldt wanneer je `UDP_PORTS`-bereik deze poorten niet bevat. Als elke
poort herschreven terugkomt, herschrijft iets elke poort; zie hieronder.

Als je het script zonder het inkomende pakket uitvoert, vindt het alleen het secundaire paareffect.
Daarvoor werkt het nog steeds, binnen de netwerknamespace van de node en terwijl de node draait:

```bash
curl -fsSLo /tmp/stun_port_pair.py \
  https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
docker run --rm --network container:cashpilot-mysterium \
  -v /tmp/stun_port_pair.py:/t.py:ro python:3.15.2-alpine python /t.py
```

Op een router die ook poorten paart, komt de even poort van elk paar herschreven terug:

```
34101 -> 34101  kept
34100 -> 46948  REWRITTEN
34103 -> 34103  kept
34102 -> 46950  REWRITTEN
```

Op een goed werkende verbinding komt elke poort met zijn eigen nummer terug. Wanneer elke poort herschreven
terugkomt, zegt het script dat apart: dat is een NAT die elke poort herschrijft (symmetrische NAT,
carrier-grade NAT, een VPN of de eigen NAT van Docker Desktop). De test meet alleen poorten zonder
doorschakeling en zegt dus niet of jouw doorschakeling van `UDP_PORTS` de node bereikt: dat doet de eigen
poortcontrole van de node. Achter carrier-grade NAT bereikt geen enkele doorschakeling hem; achter een VPN
alleen een waarvan de provider UDP-poorten naar jou doorschakelt. Het script eindigt met
0 wanneer elk paar is getest en elke poort zijn nummer behield, 1 wanneer er een werd herschreven,
2 wanneer geen enkele STUN-server antwoordde en 3 wanneer niets werd herschreven maar een paar niet
volledig kon worden getest (een poort die niet kon binden of geen antwoord kreeg), dus dan zegt het
resultaat niets over paren; voer het opnieuw uit met een andere `--start`. Het eindigt met 4 wanneer
`--start` en `--pairs` geen echte poorten opleveren en met 5 wanneer de machine geen socket kon openen.
Het probeert eerst de STUN-server van Google en die van Cloudflare wanneer Google niet antwoordt. Het
verstuurt slechts enkele pakketten naar een publieke STUN-server en raakt de node niet aan. `--start`
kiest de eerste te testen poort (standaard 34100); houd die buiten `UDP_PORTS`, waarvan de node de poorten
vasthoudt.

**Sluit de eigen NAT van de host uit.** De pakketten van de container passeren ook de NAT van Docker op
de host voordat ze de router bereiken. Die NAT behoudt de bronpoort, tenzij twee stromen erop botsen,
wat zelden gebeurt; dan kiest hij een andere en meldt het script `REWRITTEN` bij een router die in orde
is. De herschrijving door de router herhaalt zich, een botsing niet, dus voer het script twee keer uit.
(De doorslaggevende test hierboven draait op het netwerk van de host en passeert de NAT van Docker
helemaal niet.) Om dit rechtstreeks te zien, bekijk binnen een minuut na een run de verbindingstabel van
de host (als root op de host, met de tool `conntrack` geïnstalleerd):

```bash
conntrack -L -p udp --orig-port-src 34100
```

De tweede helft van de regel is het antwoord zoals de host dat verwacht. Wanneer zijn `dport=` nog steeds
`34100` is, stuurde de host het pakket op zijn eigen poort naar buiten en vond de herschrijving verderop
plaats, bij de router. Wanneer die verschilt, heeft de NAT van de host hem gewijzigd en zegt de test niets
over de router.

**Oplossing.** Een breder `UDP_PORTS`-bereik helpt niet op dit soort router (zie *Oorzaak*). Wat wel werkt:

1. **Bridge-modus met je eigen router.** Zet het kastje van de ISP in bridge-modus (sommige ISP's noemen
   dat ONT-modus of "router off") en voer NAT uit op een eigen router die bronpoorten behoudt en
   onafhankelijk van het eindpunt mapt (wat vaak endpoint-independent mapping of "full cone" NAT wordt
   genoemd); de meeste op Linux gebaseerde routers en OpenWrt doen dat. Schakel daarna `UDP_PORTS` op je
   router door. Als het kastje van de ISP zelf een instelling met een van die namen heeft, kan inschakelen
   ervan voldoende zijn. Nadeel: het hele huis is enkele minuten offline en de hulp van de ISP kan nodig
   zijn.

Zonder resultaat geprobeerd: de poortcontrole van de node overslaan. Met `traversal = "holepunching"`
in `config-mainnet.toml` van de node slaat de node de handmatige methode en zijn poortcontrole over en
valt hij terug op hole punching. Op een node met dit probleem draaide dit 90 minuten: bij elke
configuratie-uitwisseling werd `Method:holepunching Success:true` gelogd, maar geen enkele koper bevestigde
ooit en geen enkele sessie startte, en de monitoring bleef mislukken. De pogingen stopten na het
configuratie-antwoord van de node via NATS, voordat er pakketten tussen de peers waren uitgewisseld, dus
een deel van de oorzaak kan bij de koper liggen; dat is nog niet volledig verklaard. We raden dit niet aan.

Voer de doorslaggevende test na de wijziging opnieuw uit. Zodra een poort die een inkomend pakket heeft
gekregen, zijn nummer behoudt, scoort de monitoring van Mysterium de node binnen enkele uren opnieuw,
vervoeren de volgende sessies gegevens en verdwijnt het item **Needs fixing** vanzelf.

### WebUI-adres { #webui-address }

De node draait in zijn eigen netwerknamespace op de afgeschermde bridge van CashPilotClub. Zijn WebUI
luistert op elk adres binnen die namespace en de worker publiceert poort 4449 op de hostadressen in
`UI_ADDRESS`. Standaard is dat alleen `127.0.0.1`: niets buiten de machine kan hem bereiken en
CashPilotClub heeft hem niet nodig. De worker leest het saldo en levensduurtotaal van de node uit de
eigen Tequila API van de node, binnen de container.

Om er een reverse proxy voor te zetten, voeg je het ene adres toe waarmee de proxy verbinding maakt en
houd je `127.0.0.1` als eerste, bijvoorbeeld `127.0.0.1,172.18.0.1`:

- **Proxy in Docker op dezelfde machine:** de gateway van het Docker-netwerk van de proxy
  (`docker network inspect <network> --format '{{(index .IPAM.Config 0).Gateway}}'`).
  Alleen containers op dat netwerk kunnen hem bereiken. Maak dat netwerk voordat de node wordt uitgerold:
  Docker weigert op een adres te publiceren dat de host niet heeft en het uitrollen mislukt.
- **Proxy op een andere machine:** het LAN-adres van deze machine. Alles op het LAN kan de WebUI dan
  bereiken. Een gepubliceerde poort gaat via de doorschakeling van Docker, dus een `INPUT`-regel op de
  host beperkt hem niet; beperk hem met een regel in de `DOCKER-USER`-chain of houd de proxy op dezelfde
  machine.

Nooit `0.0.0.0`: dat publiceert de WebUI op elk adres van de machine. De Tequila API (4050) wordt nooit
gepubliceerd; de WebUI bereikt hem vanuit de node.

Een WebUI-pagina die vanaf een andere machine eindeloos blijft laden, betekent dat iets op het pad het
verzoek zonder melding blokkeert: NAT, een hypervisor zonder poortdoorschakeling of een firewall. De browser
wacht tot een time-out optreedt. Controleer twee dingen. Ten eerste: is 4449 gepubliceerd op het adres dat
je hebt geopend (`docker ps` toont de bindingen)? Zo niet, dan toont een gewoon LAN meteen "connection
refused", maar een NAT of firewall ertussen verandert dat in het eindeloze wachten. Ten tweede: als 4449
daar wel is gepubliceerd, kan een firewall op het pad het nog steeds blokkeren: sta het toe in de
`DOCKER-USER`-chain of schakel het door op de hypervisor. De SSH-tunnel
(`ssh -L 4449:127.0.0.1:4449 <host>`, ga daarna in je browser naar `http://127.0.0.1:4449`) omzeilt beide.

De knop **Node settings** op my.mystnodes.com verwijst naar het lokale IP-adres dat de node meldt. Voor
een node op de bridge van CashPilotClub is dat normaal het interne adres van de container, dus de knop
kan de WebUI niet openen. Gebruik in plaats daarvan de SSH-tunnel
([mysteriumnetwork/node#3535](https://github.com/mysteriumnetwork/node/issues/3535)).

Stel dit in in het uitrolformulier en rol de node van die machine opnieuw uit; elke worker bewaart zijn
eigen waarde. Om terug te gaan naar alleen loopback, vul je `localhost` in: het formulier beschouwt de
vooraf ingevulde `127.0.0.1` als onaangeroerd en behoudt het voor die machine vastgelegde adres.

### Activiteitspagina { #activity-page }

Omdat de node een eigen netwerknamespace heeft, leest de pagina [Activiteit](../activity.md) hem zoals
elke andere verdien-app. Verkeer dat de node voor VPN-klanten doorstuurt, wordt door de kernel binnen die
namespace gerouteerd en verschijnt daar niet.

## Problemen oplossen { #troubleshooting }

### "Draait maar verdient niets": monitoring mislukt, kwaliteit 0 { #running-but-not-earning-monitoring-failed-quality-0 }

**Symptoom.** De container draait en zijn logboeken zien er gezond uit. MystNodes stuurt je een e-mail met
*"we kunnen zijn status tijdelijk niet volgen"*. Het dashboard toont geen kwaliteitsscore en de inkomsten
blijven gelijk.

**Oorzaak.** De node kan zijn VPN-interface niet activeren. Er zijn twee manieren waarop dat gebeurt, en
van buitenaf zien ze er hetzelfde uit: de node start nog steeds, registreert nog steeds en adverteert zich
nog steeds aan het netwerk, maar vervoert geen verkeer.

1. **`/dev/net/tun` ontbreekt in de container.** Mysterium levert `wireguard` en `dvpn` daardoor.
2. **De container mist de capabilities `SETUID` en `SETGID`.** De node draait als root en configureert
   zijn interface en firewall nog steeds via `sudo ip ...` en `sudo iptables ...`. sudo wisselt onderweg
   van uid en gid, en een container die met `--cap-drop ALL` is gestart, kan dat niet tenzij die twee
   capabilities worden teruggevoegd. Het apparaat kan aanwezig en correct zijn en de node kan het nog
   steeds niet gebruiken.

**Bevestig het.** Vraag het aan de node zelf. Zijn Tequila API (4050) is niet op de host gepubliceerd,
dus vraag het vanuit de container:

```bash
docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-agent-statuses
```

Een ontbrekend apparaat (oorzaak 1) ziet er als volgt uit:

```json
{"statuses":{"data_transfer":{"tun_device_problem":14},
             "scraping":{"tun_device_problem":14},
             "monitoring":{"connect_fail":5,"tun_device_problem":1}}}
```

Wanneer het apparaat aanwezig is en de capabilities ontbreken (oorzaak 2), meldt de node alleen
`connect_fail`:

```json
{"statuses":{"data_transfer":{"connect_fail":2},
             "monitoring":{"connect_fail":2},
             "scraping":{"connect_fail":4}}}
```

In beide gevallen geeft `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-status`
`{"status":"failed"}` terug.

Controleer daarna elke oorzaak. Beide commando's draaien binnen de eigen beperkingen van de container,
dus ze mislukken precies wanneer de node dat doet:

```bash
docker exec cashpilot-mysterium ls -l /dev/net/tun
# "No such file or directory" means cause 1

docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
# "sudo: PERM_SUDOERS: setresuid(-1, 1, -1): Operation not permitted" means cause 2
```

Oorzaak 2 is ook zichtbaar in het logboek van de container, bij het starten en bij elke geprobeerde sessie:

```bash
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'   # anything above 0
```

**Oplossing.** Als CashPilotClub de container heeft uitgerold, **rol Mysterium dan opnieuw uit vanaf het
dashboard** met CashPilotClub v1.36.6 of nieuwer en de worker op dezelfde versie. Het dashboard vermeldt
de node onder **Needs fixing** met een knop **Redeploy** (Opnieuw uitrollen). De catalogus declareert het
apparaat en de capabilities, bij opnieuw uitrollen worden beide toegepast en het volume `mysterium-data`
wordt hergebruikt, zodat de node zijn identiteit behoudt.

Controleer eerst de mount:
`docker inspect cashpilot-mysterium --format '{{range .Mounts}}{{.Type}} {{.Name}}{{.Source}}{{println}}{{end}}'`.
Als daar `bind` staat, is de container buiten CashPilotClub gemaakt of gewijzigd en zou opnieuw uitrollen
hem naar het volume `mysterium-data` verplaatsen, dat een andere identiteit bevat. Gebruik voor die
container de handmatige stappen hieronder.

Voor een container die buiten CashPilotClub is gemaakt, maak hem opnieuw met het apparaat en de drie
capabilities. Mount **dezelfde** datamap of hetzelfde volume die de container nu gebruikt
(`docker inspect cashpilot-mysterium --format '{{json .Mounts}}'`); een andere start een nieuwe
node-identiteit.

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

Als een reverse proxy de WebUI van deze node bereikt, voeg dan een `-p <address>:4449:4449` toe voor elk
adres waarmee hij verbinding maakt. De bewaking van de worker dekt alleen nodes die CashPilotClub heeft
uitgerold, dus deze handgemaakte container wordt gemaakt maar niet gestart en heeft geen herstartbeleid:
Docker mag hem niet starten voordat de worker de afscherming heeft geplaatst. Start hem, nu en na elke
herstart, alleen wanneer de hostregel van de afscherming aanwezig is (nftables-backend; test bij de
`iptables-legacy`-backend in plaats daarvan `sudo iptables-legacy -t mangle -S CP-IN | grep -q host`):

```bash
sudo nft list table ip cashpilot 2>/dev/null | grep -q 'comment "host"' \
  && docker start cashpilot-mysterium || echo "fence not in place: node left stopped"
```

Net als bij de worker controleert dit dat de tabel aanwezig is, niet elke regel erin. Opnieuw uitrollen
vanaf het dashboard neemt deze container niet over: achter de Docker-socketproxy kan de worker een
container die hij niet zelf heeft gestart niet stoppen of verwijderen, dus het opnieuw uitrollen mislukt
totdat je deze zelf verwijdert. Een node die de worker uitrolt, behoudt zijn identiteit op het volume
`mysterium-data`, dus het is een nieuwe node tenzij dat volume de gegevens van deze node al bevat.

Controleer of het heeft gewerkt:

```bash
docker exec cashpilot-mysterium sh -c 'ip tuntap add dev probe mode tun && echo TUN_OK && ip link del probe'
docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'        # expect 0
docker logs cashpilot-mysterium 2>&1 | grep -i wireguard | tail -3   # expect "Wireguard: started"
```

**Je identiteit is veilig.** Hij bevindt zich in de gemounte datamap (`/var/lib/mysterium-node/keystore/`),
niet in de container, dus de container opnieuw maken behoudt dezelfde node-identiteit en zijn opgebouwde
reputatie. Bevestig dit met `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/identities`
(de Tequila API luistert alleen binnen de node); het adres moet ongewijzigd zijn.

**Op de host** moet `/dev/net/tun` bestaan (`ls -l /dev/net/tun`). Als dat niet zo is, laad de module dan
met `modprobe tun`.

De eigen monitoring van MystNodes heeft na de oplossing enige tijd nodig om een node opnieuw te scoren.
Beoordeel de node pas na enkele uren aan de hand van het dashboard in plaats van aan de hand van zijn eigen
`monitoring-agent-statuses`.

> **Opgelost in de catalogus.** Sinds v1.5.1 is `/dev/net/tun` gedeclareerd en sinds v1.36.6 de capabilities
> `SETUID` en `SETGID`, dus een container die CashPilotClub uitrolt, krijgt dit alles. Een eerder uitgerolde
> container behoudt zijn oude configuratie totdat je hem vanuit de UI opnieuw uitrolt.
