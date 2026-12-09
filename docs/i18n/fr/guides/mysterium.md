---
source_hash: d6cbae817f72
---
# MystNodes { #mystnodes }

> **Catégorie :** Partage de bande passante | **État :** Actif
>
> **Site web :** [mystnodes.com](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE)
>
> <small>Lien de parrainage : le mainteneur de CashPilotClub peut toucher une commission grâce à lui.</small>

## Description { #description }

MystNodes (Mysterium Network) est un réseau décentralisé de VPN et de proxys reposant sur la technologie blockchain. Vous gagnez des jetons MYST en exécutant un nœud qui fournit des services de VPN, de proxy et d’extraction de données aux utilisateurs. Le nœud nécessite les capacités NET_ADMIN, SETUID et SETGID ainsi qu’un périphérique TUN, qu’il utilise dans son propre espace de noms réseau sur le bridge des apps de gains protégé par la barrière. Il comprend une interface web intégrée pour sa gestion. Il fonctionne sur les connexions résidentielles comme sur les VPS, mais le bonus de parrainage n’est versé que pour les nœuds utilisant une IP résidentielle.

## Estimation des gains { #earning-estimates }

| Mesure | Valeur |
|--------|-------|
| Fourchette mensuelle | 0 à 10 $ (estimation) |
| Par | appareil |
| Retrait minimum | 5 MYST |
| Fréquence des paiements | Règlement on-chain automatique chaque fois qu’un nœud détient 5 MYST non réglés |
| Moyens de paiement | Crypto |

> Gains en jetons MYST. Les IP résidentielles rapportent nettement plus. La WebUI du nœud se trouve sur le port 4449 pour la gestion, publiée uniquement sur la machine qui l’exécute (127.0.0.1) ; depuis une autre machine, ouvrez d’abord un tunnel SSH (`ssh -L 4449:127.0.0.1:4449 <host>`, puis consultez `http://127.0.0.1:4449`), ou placez un reverse proxy devant (voir **Adresse de la WebUI** ci-dessous). Les VPS sont acceptés. Important : après le premier lancement, définissez votre portefeuille bénéficiaire (de règlement) via la WebUI ou la CLI du nœud pour qu’il corresponde à votre compte mystnodes.com -- cela associe les gains on-chain à votre tableau de bord cloud.

> **Un nœud par IP publique.** Mysterium impose strictement un seul nœud actif par adresse IP publique. Les nœuds supplémentaires sur la même IP apparaissent comme hors ligne et ne rapportent rien. N’exécutez pas le service sur un téléphone si un nœud Docker tourne déjà sur le même réseau. Utilisez des IP publiques distinctes (par exemple un double WAN ou des emplacements différents) pour les nœuds supplémentaires. Fleet vous avertit avant le déploiement d’un second nœud derrière une adresse qui en possède déjà un.

> **Redirection de ports recommandée.** Redirigez la plage UDP du nœud pour maximiser les gains ; voir **Redirection de ports** ci-dessous. Sans cela, de nombreuses sessions VPN et proxy ne parviennent pas à se connecter, ce qui réduit les revenus. Le nœud s’exécute sur le bridge protégé par la barrière de CashPilotClub, ou sur votre propre réseau (`CASHPILOT_CONTAINER_NETWORK`), où vous devez fournir les règles de pare-feu (voir [Isolement](../isolation.md)), avec les capacités `NET_ADMIN`, `SETUID` et `SETGID`.

## Retirer ses gains { #cashing-out }

Aucun bouton à actionner. Chaque nœud effectue lui-même son règlement sur Polygon dès qu’il détient 5 MYST non réglés. Environ 21 % partent en frais (les 20 % de frais Hermes plus de faibles frais de transaction), si bien qu’environ 3,9 MYST parviennent au portefeuille bénéficiaire par règlement. La TequilAPI de chaque nœud répertorie ses règlements sur /transactor/settle/history. Le montant « total earnings » (gains totaux) sur MystNodes ne couvre que les 30 derniers jours ; ce n’est ni un solde ni un total cumulé depuis le début. Les MYST de bonus du programme de récompenses MystNodes ne sont pas réglés automatiquement : réclamez-les sur la page Rewards (Récompenses), dans les 30 jours suivant leur distribution selon le centre d’aide de MystNodes.

## Prérequis { #requirements }

| Prérequis | Valeur |
|-------------|-------|
| IP résidentielle | Non |
| Bande passante minimale | Aucune |
| GPU requis | Non |
| Stockage minimal | Aucun |
| Plateformes prises en charge | Docker, Windows, macOS, Linux, Android, extension de navigateur |

## Instructions de configuration { #setup-instructions }

### 1. Créer un compte { #1-create-an-account }

Inscrivez-vous sur [MystNodes](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE).

<small>Lien de parrainage : le mainteneur de CashPilotClub peut toucher une commission grâce à lui.</small>

### 2. Obtenir vos identifiants { #2-get-your-credentials }

Le nœud lui-même n’a besoin d’aucun identifiant et ses deux réglages ont des valeurs par défaut. CashPilotClub se connecte à MystNodes avec l’e-mail et le mot de passe de votre compte, sous **Settings → Earnings collection** (Paramètres → Collecte des gains) ; le solde et les montants cumulés proviennent du nœud lui-même, que le worker interroge.

### 3. Déployer avec CashPilotClub { #3-deploy-with-cashpilot }

Dans l’interface web de CashPilotClub, ouvrez **Catalog** (Catalogue) et cliquez sur **Add** (Ajouter) sur la ligne **MystNodes**, ou cliquez sur **+ Add service** (+ Ajouter un service) dans la barre supérieure et sélectionnez-le à cet endroit. Les deux champs ont des valeurs par défaut fonctionnelles, vous pouvez donc cliquer directement sur **Deploy MystNodes** (Déployer MystNodes).

## Configuration Docker { #docker-configuration }

- **Image :** `mysteriumnetwork/myst`
- **Plateformes :** linux/amd64, linux/arm64, linux/arm/v7

### Variables d’environnement { #environment-variables }

| Variable | Valeur par défaut | Rôle |
|---|---|---|
| `UI_ADDRESS` | `127.0.0.1` | Les adresses de l’hôte sur lesquelles la WebUI du nœud (port 4449) est publiée. Séparées par des virgules, sans espaces. |
| `UDP_PORTS` | `23000:23029` | Les ports UDP que le nœud utilise pour les sessions, sous la forme `start:end`. Redirigez la même plage. Maintenez-la sous 32768 (voir *Redirection de ports*). Pour revenir à la valeur par défaut après l’avoir modifiée, supprimez le service de cette machine (son volume de données est conservé), puis redéployez. |

### Redirection de ports { #port-forwarding }

Chaque session tente d’abord de joindre directement le nœud sur sa plage UDP et, en cas
d’échec, recourt au hole punching, que de nombreux acheteurs ne parviennent pas à utiliser. Le nœud utilise
uniquement la plage définie dans `UDP_PORTS` (par défaut `23000:23029`), donc redirigez exactement cette
plage. Créez une seule règle sur votre routeur :

| Champ | Valeur |
|---|---|
| Protocole | UDP |
| Ports externes | 23000-23029 (votre `UDP_PORTS`) |
| Ports internes | les mêmes, 23000-23029 |
| IP interne | l’adresse LAN de la machine qui exécute le nœud |

Avant de choisir une plage, lisez
[Choisir la plage de ports UDP](../mysterium-fence.md#choosing-the-udp-port-range) :
si un autre programme occupe un seul port de cette plage, le nœud ne peut pas démarrer, et une
plage située dans la plage de ports éphémères de Linux peut contenir un port attribué aléatoirement. Vous déplacez un
nœud déployé jusqu’à la version 2.0.6 ? Suivez
[Placer votre nœud Mysterium derrière la barrière](../mysterium-fence.md).

Attribuez à cette machine une adresse LAN fixe (une réservation DHCP), sinon la règle pointera
vers le mauvais hôte après un changement de bail. UPnP ne fonctionne pas : le nœud se trouve derrière
la barrière du LAN, qui bloque le routeur, donc il ne peut pas demander de redirection au routeur.
Redirigez la plage manuellement. La DMZ est un dernier recours. La DMZ d’un routeur envoie
tout le trafic entrant restant vers l’hôte du nœud, ce qui peut exposer à internet d’autres services
de cette machine. N’utilisez la DMZ que sur un hôte dédié sans autre service
à l’écoute, ou avec un pare-feu d’hôte qui bloque le trafic entrant en dehors de
la plage UDP du nœud.

Le nœud s’exécute sur le bridge protégé par la barrière de CashPilotClub, et le worker publie la plage
en 1:1 sur la machine (`23000/udp` vers `23000/udp`, et ainsi de suite), donc la redirection sur
le routeur est identique à celle utilisée lorsque le nœud partageait le réseau de l’hôte.

Maintenez la plage sous 32768. Les ports 32768 à 60999 constituent la plage éphémère de Linux : n’importe quel programme de la machine (une résolution DNS, un client de jeu, un navigateur) peut en occuper un momentanément. Sur le réseau de l’hôte, le nœud se contentait d’ignorer un port occupé, mais Docker publie la plage dans son ensemble, si bien qu’un seul port occupé fait échouer le démarrage du nœud. Le worker rétablit alors le nœud précédent et indique quel port était occupé.

Chaque session utilise environ deux ports, donc les 30 ports par défaut permettent environ 15
sessions simultanées, soit plus que ce qu’un nœud domestique reçoit. Une plage de 20 à 30 ports
suffit. Une plage plus large coûte davantage et ne résout rien. Avec le proxy userland par défaut de Docker,
chaque port publié coûte environ 2,5 Mo de mémoire (Docker
lance deux petits processus de proxy par port ; 101 ports ont mobilisé environ 250 Mo) ;
avec `"userland-proxy": false`, ces processus n’existent pas. Dans les deux cas,
le démarrage et la suppression du nœud prennent plus de temps à chaque port supplémentaire : 101 ports ont nécessité 3,7 s au
démarrage et 7,1 s à la suppression, 300 ports ont nécessité 11,7 s et 19,2 s, et 1 000 ports 51 s et
84 s. CashPilotClub accepte une plage d’au plus 300 ports. Un nœud déjà en cours d’exécution
avec une plage plus large continue de fonctionner, mais son redéploiement est refusé tant que la
plage n’est pas réduite. Si toutes les sessions d’un nœud échouent, ce n’est pas par manque de ports ; voir
[Routeurs qui réécrivent les ports source UDP](#routers-that-rewrite-udp-source-ports).
La valeur par défaut était `56000:56100` jusqu’à la
2.0.6 et `56000:56029` dans les versions 2.0.7 et 2.1.0, deux plages situées dans la plage éphémère. Lors d’un redéploiement, un nœud conserve
la plage enregistrée, sauf si celle-ci dépasse
300 ports. Pour la modifier, définissez `UDP_PORTS` sur une
plage libre sous 32768 autre que la valeur par défaut, comme `23100:23129`, adaptez
la redirection du routeur en conséquence, puis redéployez. Une valeur égale à la valeur par défaut est interprétée
comme un champ laissé tel quel, donc la plage enregistrée serait conservée. Pour adopter
la valeur par défaut elle-même, supprimez le service de cette machine (son volume de données est conservé),
puis redéployez.

Vous pouvez aussi conserver la plage enregistrée et la réserver sur l’hôte afin que le noyau cesse
d’attribuer ses ports à d’autres programmes, puis redéployer sans toucher au
routeur. Pour
`56000:56100`, sur la machine qui exécute le nœud, commencez par lire
`sysctl net.ipv4.ip_local_reserved_ports` : si des plages y sont déjà répertoriées, ajoutez
`56000-56100` à celles-ci, séparées par des virgules, et utilisez la liste complète dans les deux
commandes ci-dessous, sinon la première supprime les réservations existantes.

```bash
sudo sysctl -w net.ipv4.ip_local_reserved_ports=56000-56100
echo 'net.ipv4.ip_local_reserved_ports = 56000-56100' | sudo tee /etc/sysctl.d/90-mysterium-ports.conf
```

Le fichier sous `/etc/sysctl.d/` conserve ce réglage après un redémarrage. Une réservation empêche seulement
le noyau d’attribuer ces ports de lui-même : un programme de la machine
qui se lie explicitement à l’un d’eux par son numéro l’occupe quand même, et le démarrage du nœud échoue comme
auparavant. Le worker ne peut pas lire le réglage de l’hôte (il s’exécute sur son propre réseau,
qui possède sa propre copie), donc l’avertissement de Fleet concernant la plage persiste après sa
réservation ; une fois la plage réservée, redéployez malgré tout.

**Un autre fichier sysctl peut annuler la réservation au démarrage.** Les fichiers sont lus
dans l’ordre et le dernier qui définit `net.ipv4.ip_local_reserved_ports` l’emporte. Si un
fichier trié plus tard, comme `99-something.conf`, le définit aussi pour un autre
programme, votre réservation disparaît au prochain redémarrage, sans aucune indication.
Trouvez tous les fichiers qui le définissent :

```bash
# The file names are the "# /path" header lines; systemd-sysctl is usually not on PATH
# (older Debian without a merged /usr: /lib/systemd/systemd-sysctl)
/usr/lib/systemd/systemd-sysctl --cat-config | grep -E '^# /|reserved_ports'
# without systemd, as root so no file is skipped:
sudo grep -Rn reserved_ports /etc/sysctl.conf /etc/sysctl.d/ /run/sysctl.d/ \
  /usr/local/lib/sysctl.d/ /usr/lib/sysctl.d/ /lib/sysctl.d/ 2>/dev/null
```

Dans la première sortie, la ligne `reserved_ports` appartient à l’en-tête situé juste au-dessus.

Placez la liste combinée complète dans un seul fichier, commentez la ligne dans tous les autres
fichiers qui la définissent, puis lisez à nouveau `sysctl net.ipv4.ip_local_reserved_ports`
après le prochain redémarrage. Si l’autre fichier appartient à un paquet ou à un outil qui
le réécrit, votre modification ne durera pas : donnez plutôt à votre fichier un nom qui se trie après
le sien, afin que la liste combinée soit lue en dernier. Avec `systemd-sysctl` (la
première commande ci-dessus), le dernier fichier de sa sortie l’emporte ; il ne lit
`/etc/sysctl.conf` que par un lien `99-sysctl.conf`, donc un fichier dont le nom
se trie après celui-ci, comme `zz-mysterium.conf`, continue de le remplacer. Avec
`sysctl --system` et sans systemd, `/etc/sysctl.conf` est lu après tous les
répertoires et aucun nom de fichier ne se trie après lui : si l’autre définition s’y trouve, placez
la liste combinée sur cette ligne. Si un outil réécrit `/etc/sysctl.conf` lui-même,
définissez la liste combinée dans les propres réglages de cet outil, sinon sa prochaine réécriture supprimera
votre réservation.

**Votre propre pare-feu dans `DOCKER-USER` peut bloquer les sessions.** Une fois le
nœud sur le bridge de CashPilotClub, les paquets des clients destinés à sa plage UDP sont transmis
à un conteneur et ne sont plus livrés à l’hôte lui-même. Ils traversent la chaîne
`DOCKER-USER` de Docker. Si la vôtre se termine par une règle qui bloque ce qui provient
d’internet, comme `-i <wan interface> -j DROP`, chaque session vers la
plage redirigée y est bloquée. Ajoutez une règle directement au-dessus de ce blocage,
avec votre propre interface et votre plage, et sous les règles de refus que vous avez déjà,
afin que celles-ci continuent de s’appliquer. Elle renvoie le paquet aux règles propres de Docker
au lieu de l’accepter, donc le filtre de Docker pour les ports non publiés continue de
s’appliquer. Trouvez la position du blocage avec
`sudo iptables -L DOCKER-USER --line-numbers` et insérez la règle à ce numéro. `cp-isolated` est le bridge créé par CashPilotClub ; sur un
réseau qui vous appartient (`CASHPILOT_CONTAINER_NETWORK`), utilisez le bridge de ce réseau :

```bash
sudo iptables -I DOCKER-USER <drop's line number> -i <wan interface> -o cp-isolated -p udp --dport <start>:<end> \
  -m conntrack --ctstate DNAT --ctorigdstport <start>:<end> -j RETURN
```

Docker a déjà réécrit la destination lorsqu’un paquet atteint cette
chaîne, donc `--dport` seul correspondrait aussi à un autre conteneur qui fait correspondre un
autre port de l’hôte à un port de cette plage. La correspondance `--ctorigdstport` vérifie
également le port auquel le paquet était destiné, et `--ctstate DNAT` vérifie que Docker
l’a réécrit, ce qui ne concerne qu’un port publié. Le nœud publie sa plage en 1:1 et
détient ces ports de l’hôte, donc seules ses propres sessions correspondent.

Enregistrez ensuite la règle à l’endroit depuis lequel votre démarrage charge les règles (par exemple
`/etc/iptables/rules.v4` avec `netfilter-persistent`), dans le même ordre, sinon
elle disparaît après un redémarrage. Comparez le fichier enregistré à la chaîne active
(`sudo iptables -S DOCKER-USER`), car ils peuvent diverger, et vérifiez à nouveau la
chaîne active après le prochain redémarrage.

Le contrôle propre au nœud le confirme. Notez l’heure juste après la modification,
attendez une nouvelle session, puis lisez uniquement le journal à partir de cette heure, afin qu’une
réussite plus ancienne ne puisse pas être prise pour cette confirmation :

```bash
T=$(date -u +%Y-%m-%dT%H:%M:%SZ)   # right after the change
# ...after a new session:
docker logs --since "$T" cashpilot-mysterium 2>&1 | grep -E 'are reachable|Failed to check manual ports'
```

La sortie devrait afficher `All ports [...] are reachable`. Cette ligne couvre les ports indiqués
entre crochets, donc comparez-les à votre plage.

**Vérifiez.** Après quelques sessions, sur la machine qui exécute le nœud :

```bash
docker logs cashpilot-mysterium 2>&1 | grep -o 'Method:[a-z]* Success:[a-z]*' | sort | uniq -c
```

`Method:manual Success:true` signifie que les paquets des acheteurs atteignent le nœud par la
redirection. Cela ne prouve pas que les sessions fonctionnent : il faut aussi que les
réponses du nœud partent des ports qu’il a annoncés, et un routeur qui réécrit les ports source UDP
l’empêche alors que cette ligne reste `true` (voir
[Routeurs qui réécrivent les ports source UDP](#routers-that-rewrite-udp-source-ports)).
Seules des lignes `Method:manual Success:false`, chacune suivie de
`Method:holepunching`, signifient que la redirection ne fonctionne pas. Le `/nat/type` du nœud continue
d’indiquer `prcone`, que la redirection fonctionne ou non, donc ne vous fiez pas à cette valeur.

CashPilotClub effectue également cette vérification toutes les 30 minutes. Lorsqu’un nœud a connu au moins cinq
connexions directes échouées et aucune réussie au cours des six dernières heures, le
tableau de bord le répertorie sous **Needs fixing** (À corriger) avec la plage et l’adresse à rediriger.
L’élément disparaît de lui-même dès qu’une session se connecte directement. Un nœud qui n’a encore eu aucune
session n’est pas signalé. Le tableau de bord actualise sa liste toutes les heures ou lorsque
vous l’ouvrez.

Lors du même passage toutes les 30 minutes, le worker demande aussi au nœud lui-même, en lecture seule,
l’état de surveillance de Mysterium et les cinq dernières sessions terminées. Il
répertorie le nœud sous **Needs fixing** (À corriger) lorsque l’état de surveillance est `failed`,
et lorsque ces cinq sessions se sont toutes terminées après environ une minute sans avoir transporté de données. Une fois qu’un
`/dev/net/tun` ou des capacités `SETUID`/`SETGID` manquants sont écartés, ces deux signaux pointent vers le
problème décrit dans la section suivante.

### Routeurs qui réécrivent les ports source UDP { #routers-that-rewrite-udp-source-ports }

**Symptôme.** Le nœud est en ligne, son contrôle de ports indique
`All ports [...] are reachable` et le journal affiche `Method:manual Success:true`, mais il ne rapporte
rien. Chaque session se termine après environ 60 secondes avec 0 octet dans chaque sens :

```bash
docker exec cashpilot-mysterium wget -qO- \
  'http://127.0.0.1:4050/sessions?direction=Provided&status=Completed&page_size=10' \
  | grep -o '"duration":[0-9]*,"bytes_received":[0-9]*,"bytes_sent":[0-9]*'
```

`/node/monitoring-status` répond `{"status":"failed"}`,
`/node/monitoring-agent-statuses` affiche `connect_fail` sans
`tun_device_problem`, le contrôle STUN du nœud consigne `NATType:restricted` là où une
ligne fonctionnelle donne `full`
(`docker logs cashpilot-mysterium 2>&1 | grep -o 'NATType:[a-z]*' | sort | uniq -c`),
et la découverte de Mysterium cesse de proposer le nœud à la plupart des acheteurs. Des capacités
`SETUID`/`SETGID` ou un `/dev/net/tun` manquants produisent des symptômes très similaires ; écartez d’abord ces causes
avec [la section ci-dessous](#running-but-not-earning-monitoring-failed-quality-0).

**Cause.** Le routeur placé devant la machine utilise une correspondance dépendante de l’adresse
qui s’active après du trafic entrant. Tant que rien n’est arrivé sur
un port externe P, les flux sortants depuis P conservent leur numéro. Dès qu’un paquet
extérieur arrive sur P, chaque flux sortant ultérieur depuis P vers une adresse
différente part avec un port source réécrit. Cela se produit que le
paquet atteigne ou non quoi que ce soit : les ports que le pare-feu de l’hôte bloque sont également concernés.

Chaque session Mysterium suit exactement ce schéma. Avant une session, le contrôle de ports du
nœud demande à un serveur d’écho d’envoyer un paquet entrant vers le port de session, ce qui
marque désormais ce port. Le nœud répond ensuite à l’acheteur depuis ce port, le routeur
réécrit le port source de la réponse et le client de l’acheteur la rejette, puisqu’elle
provient d’un port que le nœud n’a jamais proposé. La session est établie, ne transporte jamais
le moindre octet et expire. Le trafic entrant fonctionne tout au long du processus, donc chaque contrôle qui ne
teste que ce sens réussit. Une plage `UDP_PORTS` plus large ne sert à rien : chaque session
marque son propre port avant de l’utiliser.

Certains de ces boîtiers (souvent un boîtier fibre du FAI avec routeur intégré)
réservent également les ports UDP sortants par paires : lorsqu’ils font correspondre le port P, ils réservent P XOR 1
(23000 et 23001, 23002 et 23003), et un flux ultérieur depuis le port partenaire
part avec un port aléatoire. Ce phénomène est réel, mais secondaire. À lui seul, il n’a réécrit
que quelques pour cent des ports, et presque aucun dans une plage large.

**Confirmez-le.** Le test décisif consiste à envoyer un paquet entrant vers un port depuis
un autre réseau, puis à demander à un serveur STUN public quel port il voit pour un flux
sortant depuis ce même port. Il nécessite une seconde machine extérieure à votre réseau domestique
(un partage de connexion de téléphone, un VPS, la connexion d’un proche) et quelques minutes avec le nœud
arrêté, car le nœud détient tous les ports de `UDP_PORTS`. CashPilotClub fournit un
petit script pour la partie STUN, sans autre dépendance que Python 3 :
[`scripts/stun_port_pair.py`](https://github.com/GeiserX/CashPilot/blob/main/scripts/stun_port_pair.py).
Exécutez-le sur un hôte Linux avec Docker Engine : Docker Desktop (macOS, Windows) place
son propre NAT devant chaque conteneur, ce qui réécrit tous les ports, quoi que fasse
le routeur.

1. Sur la machine du nœud, récupérez d’abord le script et l’image, afin que rien
   n’ait à être téléchargé pendant que l’état du routeur est encore frais :

    ```bash
    curl -fsSLo /tmp/stun_port_pair.py \
      https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
    docker pull python:3.15.2-alpine
    ```

2. Choisissez deux ports impairs dans `UDP_PORTS`, par exemple `23011` et `23021`, puis arrêtez le
   nœud avec **Stop** (Arrêter) sur le tableau de bord de CashPilotClub. Un simple `docker stop` n’est pas
   enregistré comme un arrêt volontaire, donc le worker peut redémarrer le nœud
   au milieu du test. Choisissez des ports impairs parce que le script teste d’abord le port impair
   de chaque paire : son partenaire pair vient ensuite, et l’effet d’appariement
   décrit ci-dessous peut réécrire celui-ci sans aucun paquet extérieur.
3. Depuis la machine extérieure, envoyez un paquet vers `23021` sur votre adresse publique
   (et rien vers `23011`) :
   `echo x | nc -u -w1 <your public IP> 23021`.
   `nc` ne peut pas déterminer si le paquet est arrivé. Pour en être sûr, surveillez-le sur
   la machine du nœud pendant l’envoi :
   `sudo tcpdump -ni any -c 1 udp port 23021`. Si rien n’apparaît, le paquet
   est parti vers la mauvaise adresse ou la redirection ne couvre pas ce port, et
   deux ports qui reviennent tous deux `kept` ne prouvent rien.
4. Dans la minute qui suit, sur la machine du nœud, exécutez le script sur les deux paires sur
   le réseau de l’hôte :

    ```bash
    docker run --rm --network host -v /tmp/stun_port_pair.py:/t.py:ro \
      python:3.15.2-alpine sh -c 'python /t.py --start 23010 --pairs 1; python /t.py --start 23020 --pairs 1'
    ```

5. Redémarrez le nœud avec **Start** (Démarrer) sur le tableau de bord.

Lisez uniquement les deux ports impairs. Sur un routeur utilisant cette correspondance, `23021` revient
`REWRITTEN` et `23011` revient `kept`. Sur un routeur fonctionnel, les deux conservent leur
numéro. Si `23011` est également réécrit, recommencez les étapes 2 à 5 avec deux autres
ports impairs : placez le nouveau port dans les commandes `nc` et `tcpdump` de l’étape 3, et
donnez à chaque `--start` de l’étape 4 le numéro pair immédiatement inférieur à l’un de vos deux
ports. Faites de même lorsque votre plage `UDP_PORTS` ne contient pas ces ports. Si chaque port revient réécrit,
quelque chose réécrit tous les ports ; voir ci-dessous.

Sans le paquet entrant, le script ne détecte que l’effet d’appariement
secondaire. Il fonctionne toujours pour cela, dans l’espace de noms réseau du nœud, avec le
nœud en cours d’exécution :

```bash
curl -fsSLo /tmp/stun_port_pair.py \
  https://raw.githubusercontent.com/GeiserX/CashPilot/main/scripts/stun_port_pair.py
docker run --rm --network container:cashpilot-mysterium \
  -v /tmp/stun_port_pair.py:/t.py:ro python:3.15.2-alpine python /t.py
```

Sur un routeur qui apparie également les ports, le port pair de chaque paire revient réécrit :

```
34101 -> 34101  kept
34100 -> 46948  REWRITTEN
34103 -> 34103  kept
34102 -> 46950  REWRITTEN
```

Sur une connexion fonctionnelle, chaque port revient avec son propre numéro. Lorsque chaque port
revient réécrit, le script le signale séparément : il s’agit d’un NAT qui
réécrit tous les ports (un NAT symétrique, un NAT de niveau opérateur, un VPN ou le
NAT propre à Docker Desktop). Le test ne mesure que les ports sans redirection, donc il n’indique
pas si votre redirection de `UDP_PORTS` atteint le nœud : c’est le contrôle de ports propre au
nœud qui le fait. Derrière un NAT de niveau opérateur, aucune redirection ne l’atteint ; derrière un VPN,
seule une redirection dont le fournisseur vous transmet des ports UDP fonctionne.
Le script se termine avec le code
0 lorsque chaque paire a été testée et que chaque port a conservé son numéro, 1 lorsqu’un port a été
réécrit, 2 lorsqu’aucun serveur STUN n’a répondu, et 3 lorsque rien n’a été réécrit,
mais qu’une paire n’a pas pu être testée entièrement (un port qui n’a pas pu être lié ou n’a reçu
aucune réponse), donc le résultat ne dit rien sur l’appariement ; relancez-le avec
un autre `--start`. Il se termine avec le code 4 lorsque `--start` et `--pairs` ne donnent pas de vrais
ports, et 5 lorsque la machine n’a pas pu ouvrir de socket. Il essaie d’abord le serveur STUN de Google, puis celui de Cloudflare lorsque
Google ne répond pas. Il n’envoie que quelques paquets à un serveur STUN public ; il ne
touche pas au nœud. `--start` choisit le premier port à tester (34100 par défaut) ;
maintenez-le en dehors de `UDP_PORTS`, dont le nœud détient les ports.

**Écartez le NAT propre à l’hôte.** Les paquets du conteneur traversent également le NAT de Docker
sur l’hôte avant d’atteindre le routeur. Ce NAT conserve le port source,
sauf si deux flux entrent en conflit sur celui-ci, ce qui est rare ; il en choisit alors un autre et
le script signale `REWRITTEN` alors que le routeur fonctionne correctement. La réécriture du
routeur se répète, contrairement à un conflit, donc exécutez le script deux fois. (Le test décisif
ci-dessus s’exécute sur le réseau de l’hôte et ne traverse pas du tout le NAT de Docker.)
Pour le voir directement, examinez la table de connexions de l’hôte dans la minute qui suit une
exécution (en tant que root sur l’hôte, avec l’outil `conntrack` installé) :

```bash
conntrack -L -p udp --orig-port-src 34100
```

La seconde moitié de la ligne correspond à la réponse attendue par l’hôte. Lorsque son
`dport=` est toujours `34100`, l’hôte a envoyé le paquet depuis son propre port et
la réécriture a eu lieu après lui, au niveau du routeur. Lorsqu’il diffère, le NAT de l’hôte
l’a modifié et le test ne dit rien sur le routeur.

**Correctif.** Une plage `UDP_PORTS` plus large ne sert à rien sur ce type de routeur (voir
*Cause*). Voici ce qui fonctionne :

1. **Mode bridge avec votre propre routeur.** Passez le boîtier du FAI en mode bridge (certains
   FAI l’appellent mode ONT ou « router off ») et effectuez le NAT sur votre propre routeur,
   qui conserve les ports source et établit des correspondances indépendamment de l’extrémité (ce qu’on
   appelle souvent endpoint-independent mapping ou NAT « full cone ») ; la plupart des
   routeurs sous Linux et OpenWrt le font. Redirigez ensuite `UDP_PORTS` sur votre routeur
   à la place. Si le boîtier du FAI lui-même possède un réglage portant l’un de ces noms, son activation
   peut suffire. Coût : toute la maison est hors ligne pendant quelques minutes
   et l’aide du FAI peut être nécessaire.

Essayé sans succès : ignorer le contrôle de ports du nœud. Avec
`traversal = "holepunching"` dans le `config-mainnet.toml` du nœud, celui-ci
ignore la méthode manuelle et son contrôle de ports, puis recourt au hole punching.
Sur un nœud affecté, il a tourné ainsi pendant 90 minutes : chaque échange de configuration consignait
`Method:holepunching Success:true`, mais aucun acheteur n’a jamais accusé réception et aucune
session n’a démarré, tandis que la surveillance restait en échec. Les tentatives se sont arrêtées après
la réponse de configuration du nœud via NATS, avant tout paquet entre les pairs, donc une partie
de la cause pourrait se trouver du côté de l’acheteur ; elle n’est pas encore entièrement expliquée. Nous ne le
recommandons pas.

Exécutez à nouveau le test décisif après la modification. Dès qu’un port ayant reçu un paquet entrant
conserve son numéro, la surveillance de Mysterium réévalue le nœud en quelques heures, les sessions suivantes
transportent des données et l’élément **Needs fixing** (À corriger) disparaît de lui-même.

### Adresse de la WebUI { #webui-address }

Le nœud s’exécute dans son propre espace de noms réseau sur le bridge protégé par la barrière de CashPilotClub. Sa
WebUI écoute sur toutes les adresses de cet espace de noms, et le worker publie le
port 4449 sur les adresses de l’hôte indiquées dans `UI_ADDRESS`. Par défaut, il s’agit uniquement de
`127.0.0.1` : rien en dehors de la machine ne peut y accéder, et CashPilotClub n’en a
pas besoin. Le worker lit le solde et les montants cumulés du nœud depuis la Tequila API propre au nœud, à l’intérieur du conteneur.

Pour placer un reverse proxy devant, ajoutez la seule adresse à laquelle le proxy se connecte et
gardez `127.0.0.1` en premier, par exemple `127.0.0.1,172.18.0.1` :

- **Proxy dans Docker sur la même machine :** la passerelle du réseau Docker
  du proxy (`docker network inspect <network> --format '{{(index .IPAM.Config 0).Gateway}}'`).
  Seuls les conteneurs de ce réseau peuvent l’atteindre. Créez ce réseau avant le déploiement du
  nœud : Docker refuse de publier sur une adresse que l’hôte ne possède
  pas, et le déploiement échoue.
- **Proxy sur une autre machine :** l’adresse LAN de cette machine. Tout appareil du LAN
  peut alors atteindre la WebUI. Un port publié passe par la redirection de Docker,
  donc une règle `INPUT` de l’hôte ne le limite pas ; limitez-le avec une règle dans la
  chaîne `DOCKER-USER`, ou gardez le proxy sur la même machine.

Jamais `0.0.0.0` : cela publierait la WebUI sur toutes les adresses de la machine.
La Tequila API (4050) n’est jamais publiée ; la WebUI y accède depuis l’intérieur
du nœud.

Une page de la WebUI qui se charge indéfiniment depuis une autre machine signifie qu’un élément sur le
chemin rejette silencieusement la requête : NAT, hyperviseur sans redirection de port ou
pare-feu. Le navigateur attend jusqu’à l’expiration du délai. Vérifiez deux choses. Premièrement,
le port 4449 est-il publié sur l’adresse que vous avez ouverte (`docker ps` affiche les liaisons) ? Si
ce n’est pas le cas, un LAN ordinaire affiche immédiatement « connection refused » (connexion refusée), mais un NAT ou un
pare-feu intermédiaire transforme cela en attente interminable. Deuxièmement, si le port 4449 y est
publié, un pare-feu sur le chemin le bloque encore : autorisez-le dans la
chaîne `DOCKER-USER`, ou redirigez-le sur l’hyperviseur. Le tunnel SSH
(`ssh -L 4449:127.0.0.1:4449 <host>`, puis consultez `http://127.0.0.1:4449`)
évite ces deux problèmes.

Le bouton **Node settings** (Paramètres du nœud) sur my.mystnodes.com renvoie à l’IP locale signalée par le nœud.
Pour un nœud sur le bridge de CashPilotClub, il s’agit normalement de l’adresse interne du conteneur,
donc le bouton ne peut pas ouvrir la WebUI. Utilisez plutôt le tunnel SSH
([mysteriumnetwork/node#3535](https://github.com/mysteriumnetwork/node/issues/3535)).

Définissez cette adresse dans le formulaire de déploiement, puis redéployez le nœud de cette machine ; chaque worker conserve
sa propre valeur. Pour revenir uniquement à la boucle locale, saisissez `localhost` : le formulaire considère
la valeur préremplie `127.0.0.1` comme inchangée et conserve l’adresse enregistrée pour cette
machine.

### Page Activity { #activity-page }

Le nœud possède son propre espace de noms réseau, donc la page [Activity](../activity.md) (Activité)
le lit comme n’importe quelle autre app de gains. Le trafic que le nœud transmet pour les clients
VPN est routé par le noyau à l’intérieur de cet espace de noms et n’y apparaît
pas.

## Dépannage { #troubleshooting }

### « En cours d’exécution, mais sans gains » : surveillance en échec, qualité 0 { #running-but-not-earning-monitoring-failed-quality-0 }

**Symptôme.** Le conteneur est actif et ses journaux semblent sains. MystNodes vous envoie un e-mail indiquant
*"we're temporarily unable to track its status"* (nous sommes temporairement dans l’incapacité de suivre son état). Le tableau de bord n’affiche aucun score de
qualité et les gains stagnent.

**Cause.** Le nœud ne parvient pas à activer son interface VPN. Deux causes peuvent en être
à l’origine et, vues de l’extérieur, elles se ressemblent : le nœud démarre toujours,
s’enregistre toujours et continue de s’annoncer au réseau, mais ne transporte aucun trafic.

1. **`/dev/net/tun` est absent du conteneur.** Mysterium fournit `wireguard`
   et `dvpn` par son intermédiaire.
2. **Le conteneur ne possède pas les capacités `SETUID` et `SETGID`.** Le nœud s’exécute
   en tant que root et configure toujours son interface et son pare-feu au moyen de
   `sudo ip ...` et `sudo iptables ...`. sudo change d’uid et de gid au passage,
   et un conteneur démarré avec `--cap-drop ALL` ne peut pas le faire sans que ces deux
   capacités soient rajoutées. Le périphérique peut être présent et correct sans que
   le nœud puisse pour autant l’utiliser.

**Confirmez-le.** Interrogez le nœud lui-même. Sa Tequila API (4050) n’est pas publiée sur
l’hôte, donc interrogez-la depuis l’intérieur du conteneur :

```bash
docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-agent-statuses
```

Un périphérique manquant (cause 1) se présente ainsi :

```json
{"statuses":{"data_transfer":{"tun_device_problem":14},
             "scraping":{"tun_device_problem":14},
             "monitoring":{"connect_fail":5,"tun_device_problem":1}}}
```

Lorsque le périphérique est présent et que les capacités manquent (cause 2), le nœud ne signale
que `connect_fail` :

```json
{"statuses":{"data_transfer":{"connect_fail":2},
             "monitoring":{"connect_fail":2},
             "scraping":{"connect_fail":4}}}
```

Dans les deux cas, `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/node/monitoring-status` renvoie
`{"status":"failed"}`.

Vérifiez ensuite chaque cause. Les deux commandes s’exécutent dans les limites propres au conteneur, donc
elles échouent exactement quand le nœud échoue :

```bash
docker exec cashpilot-mysterium ls -l /dev/net/tun
# "No such file or directory" means cause 1

docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
# "sudo: PERM_SUDOERS: setresuid(-1, 1, -1): Operation not permitted" means cause 2
```

La cause 2 apparaît aussi dans le journal du conteneur, au démarrage et à chaque tentative de
session :

```bash
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'   # anything above 0
```

**Correctif.** Si CashPilotClub a déployé le conteneur, **redéployez Mysterium depuis le
tableau de bord** avec CashPilotClub v1.36.6 ou plus récent, en utilisant un worker de la même version.
Le tableau de bord répertorie le nœud sous **Needs fixing** (À corriger) avec un bouton **Redeploy** (Redéployer).
Le catalogue déclare le périphérique et les capacités, le redéploiement applique les deux
et le volume `mysterium-data` est réutilisé, donc le nœud conserve son identité.

Vérifiez d’abord le montage :
`docker inspect cashpilot-mysterium --format '{{range .Mounts}}{{.Type}} {{.Name}}{{.Source}}{{println}}{{end}}'`.
S’il indique `bind`, le conteneur a été créé ou modifié en dehors de CashPilotClub et un
redéploiement le déplacerait vers le volume `mysterium-data`, qui contient une autre
identité. Utilisez les étapes manuelles ci-dessous pour ce conteneur.

Pour un conteneur créé en dehors de CashPilotClub, recréez-le avec le périphérique et les
trois capacités. Montez le **même** répertoire ou volume de données que celui que le conteneur
utilise actuellement (`docker inspect cashpilot-mysterium --format '{{json .Mounts}}'`) ; un
autre démarre une nouvelle identité de nœud.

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

Si un reverse proxy accède à la WebUI de ce nœud, ajoutez un `-p <address>:4449:4449` pour
chaque adresse à laquelle il se connecte. La surveillance du worker ne couvre que les nœuds déployés par CashPilotClub,
donc ce conteneur fait main est créé, mais pas démarré, et n’a aucune
politique de redémarrage : Docker ne doit pas le démarrer avant que le worker ait mis la barrière
en place. Démarrez-le, maintenant et après chaque redémarrage, uniquement lorsque la règle d’hôte de la barrière
est présente (backend nftables ; avec `iptables-legacy`, testez plutôt
`sudo iptables-legacy -t mangle -S CP-IN | grep -q host`) :

```bash
sudo nft list table ip cashpilot 2>/dev/null | grep -q 'comment "host"' \
  && docker start cashpilot-mysterium || echo "fence not in place: node left stopped"
```

Cela vérifie que la table est présente, et non chacune de ses règles, comme le fait
le worker. Un redéploiement depuis le tableau de bord ne prend pas ce conteneur en charge : derrière
le proxy de socket Docker, le worker ne peut pas arrêter ni supprimer un conteneur qu’il n’a
pas démarré, donc le redéploiement échoue tant que vous n’avez pas supprimé celui-ci vous-même. Un nœud
déployé par le worker conserve son identité sur le volume `mysterium-data`, donc il s’agit
d’un nouveau nœud, sauf si ce volume contient déjà les données de ce nœud.

Vérifiez que la correction a bien été appliquée :

```bash
docker exec cashpilot-mysterium sh -c 'ip tuntap add dev probe mode tun && echo TUN_OK && ip link del probe'
docker exec cashpilot-mysterium sudo -n true && echo SUDO_OK
docker logs cashpilot-mysterium 2>&1 | grep -c 'PERM_SUDOERS'        # expect 0
docker logs cashpilot-mysterium 2>&1 | grep -i wireguard | tail -3   # expect "Wireguard: started"
```

**Votre identité est en sécurité.** Elle réside dans le répertoire de données monté
(`/var/lib/mysterium-node/keystore/`), et non dans le conteneur, donc recréer le
conteneur conserve la même identité de nœud et la réputation qu’elle a accumulée. Confirmez-le
avec `docker exec cashpilot-mysterium wget -qO- http://127.0.0.1:4050/identities`
(la Tequila API n’écoute qu’à l’intérieur du nœud) ; l’adresse doit être inchangée.

**Sur l’hôte**, `/dev/net/tun` doit exister (`ls -l /dev/net/tun`). Si ce n’est pas
le cas, chargez le module avec `modprobe tun`.

La surveillance propre à MystNodes prend un certain temps pour réévaluer un nœud après le correctif. Attendez
plusieurs heures avant de le juger d’après le tableau de bord plutôt que d’après le
`monitoring-agent-statuses` propre au nœud.

> **Corrigé dans le catalogue.** Celui-ci déclare `/dev/net/tun` depuis la v1.5.1 et les
> capacités `SETUID` et `SETGID` depuis la v1.36.6, donc un conteneur déployé par CashPilotClub
> reçoit l’ensemble. Un conteneur déployé avant cela conserve son ancienne configuration
> jusqu’à ce que vous le redéployiez depuis l’interface.
