---
source_hash: 66d4fbfd102f
---
# Boutiques d'applications { #app-stores }

Vous pouvez installer CashPilotClub depuis la boutique d'applications de plusieurs systèmes de serveur domestique.
Les paquets dotés d’un worker local installent le tableau de bord (`drumsergio/cashpilot`) et le worker
(`drumsergio/cashpilot-worker`), qui démarre et arrête les conteneurs
des services. Les modèles Unraid et les paquets CasaOS et Runtipi installent aussi
le proxy de socket Docker de `docker-compose.yml`, de sorte que leur worker
ne détient jamais le socket Docker brut. L'application TrueNAS et
le paquet de la pull request ouverte sur la boutique d'applications CasaOS montent encore le socket
Docker directement dans le worker.

Quelle que soit la boutique utilisée, gardez le tableau de bord sur votre réseau local ou votre VPN. Il peut commander
le worker, et le worker pilote Docker sur l'hôte. Là où le worker détient
lui-même le socket, cela équivaut à root sur l'hôte.

## Disponible aujourd'hui { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid nécessite une licence. Si vous n'en avez pas encore, vous pouvez l'acheter via notre [lien de parrainage](https://unraid.net/pricing?via=b4de8c). Lien de parrainage : CashPilotClub touche 10 % du prix de la licence, sans surcoût pour vous.

Cherchez **CashPilotClub** dans l'onglet Apps et installez les trois modèles :
`cashpilot` (le tableau de bord), `cashpilot-socket-proxy` et `cashpilot-worker`.

1. Installe `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`). C'est le seul conteneur qui monte `/var/run/docker.sock`, en lecture seule ; il n'a pas de réseau et embarque la politique sockguard et son empreinte dans l'image.
2. Installe `cashpilot`, puis `cashpilot-worker`. Mets le même `CASHPILOT_API_KEY` sur les deux. Le worker et le proxy partagent le dossier hôte `/var/run/cashpilot-docker`, où le proxy sert le socket filtré et écrit `policy.digest`.

Par défaut, le worker isole ses apps de gains de votre réseau local par une barrière (**LAN isolation** vaut
`auto`). Réglez **Settings**, **Docker**, **Preserve user defined networks** sur
**Yes**, sinon les apps de gains restent arrêtées après chaque redémarrage jusqu'à ce que le worker les
y replace.

Une installation antérieure au proxy garde son worker sur le socket brut, car
Community Applications ne modifie jamais un conteneur installé. Pour la migrer :

1. Arrêtez `cashpilot-worker`.
2. Étiquetez ce que l'ancien worker a créé, afin que le worker puisse encore le gérer derrière
   le proxy. Ceci s'exécute une seule fois avec le socket brut, puis se termine :

   Cette étape utilise l'outil de migration de 3.x, donc le tag `3` du worker (la dernière version 3.x). Les images 4.x du worker ne le contiennent pas.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:3 -m app.owner_migrate
   ```

   Elle conserve une copie de chaque volume qu'elle déplace sous le nom `<volume>-pre-isolation`.
   Vérifiez qu'elle a réussi : `echo $?` lancé juste après doit afficher `0`. S'il
   affiche autre chose, lisez la sortie de la commande, corrigez la cause et relancez la
   même commande. Chaque étape est enregistrée dans le dossier `cashpilot-migrate`,
   de sorte qu'une nouvelle exécution termine ce que l'exécution échouée a commencé. N'installez pas
   le proxy tant que la commande ne se termine pas avec `0`.

   Lisez ensuite la dernière ligne de sa sortie. *Migration complete* signifie que le
   worker peut tout gérer derrière le proxy. *Migration done, with N
   thing(s) left as they were* signifie que la commande a trouvé quelque chose qu'elle n'a pas pu
   déplacer, comme un volume ou un réseau qu'utilise aussi un conteneur que le worker n'a pas
   déployé. Les lignes au-dessus nomment chacun d'eux et la commande qui
   le libère. Exécutez ces commandes puis relancez la migration, jusqu'à ce que la dernière ligne
   indique *Migration complete*. Un élément que vous laissez tel quel continue de fonctionner, mais
   le worker ne peut pas le gérer derrière le proxy.
3. Installez `cashpilot-socket-proxy` comme ci-dessus.
4. Modifie `cashpilot-worker` : retire le chemin **Docker Socket** et ajoute, depuis le modèle actuel, le chemin **Filtered socket**, `DOCKER_HOST` et le paramètre supplémentaire `--label cashpilot.deployed-by=worker`. Ou supprime le conteneur et réinstalle le modèle avec le même dossier **Data**. Règle **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) sur la même version `X.Y.Z` que le proxy. Règle le **Repository** du tableau de bord sur `drumsergio/cashpilot:X.Y.Z`.

Les modèles sur https://github.com/GeiserX/CashPilot/tree/main/unraid fixent le tableau de bord, le proxy du socket et le worker sur une version exacte. Les conteneurs installés gardent leurs tags d'image enregistrés. Pour mettre à jour :

1. Arrête `cashpilot-worker`.
2. Modifie `cashpilot-socket-proxy`, règle **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) sur la version cible, puis clique sur **Apply**. Si tu viens de 3.x, vide aussi **Post Arguments** (`serve --config /config/sockguard.yaml`) et retire le chemin `/config` **Policy**, devenu inutile. Les étapes sont dans UPGRADING.md : https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#unraid-saved-cashpilot-socket-proxy-template
3. Modifie `cashpilot-worker`, règle **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) sur la même version, puis clique sur **Apply**.
4. Règle le **Repository** du tableau de bord (`drumsergio/cashpilot:X.Y.Z`) sur la même version et clique sur **Apply**.

### TrueNAS SCALE { #truenas-scale }

CashPilotClub fait partie du train **community** de TrueNAS. Ouvrez Apps, puis Discover Apps,
et cherchez **CashPilotClub**.

La définition de l'application est maintenue sur
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot et épingle
un digest d'image exact. Les bots de TrueNAS la font passer aux nouvelles versions, elle peut donc avoir
quelques versions de retard sur le CashPilotClub le plus récent.

## En attente de validation { #waiting-for-review }

### CasaOS { #casaos }

Une pull request vers la boutique d'applications CasaOS est ouverte :
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

En attendant sa fusion, installez-le comme application personnalisée : dans CasaOS, choisissez App Store,
puis Custom Install, puis Import, et collez le contenu de
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Il faut CasaOS 0.4.5 ou plus récent : depuis cette version, son gestionnaire d'applications repose sur
Docker Compose 2.23, qui lit dans le fichier la politique du proxy de socket.
Les versions plus anciennes l'ignorent, et le worker ne peut alors pas joindre Docker.

Ce fichier épingle une version exacte. Avant de l'importer, réglez les deux tags d'image
(`drumsergio/cashpilot` et `drumsergio/cashpilot-worker`) sur la version la plus récente
de https://github.com/GeiserX/CashPilot/releases. La politique du proxy
dans le fichier suit `main` ; si la page d'état du worker indique que sa politique n'est
plus à jour, importez à nouveau le fichier.

### Umbrel { #umbrel }

https://github.com/getumbrel/umbrel-apps/pull/6469

Le paquet CashPilotClub pour Umbrel installe le tableau de bord via la passerelle d’applications d’Umbrel. Au premier lancement, utilisez le mot de passe affiché par Umbrel comme jeton de configuration de CashPilotClub. Choisissez votre propre mot de passe propriétaire. Pour exécuter des services, connectez depuis la page Parc un worker hébergé sur une autre machine Linux ou une machine virtuelle.

## Préparé, pas encore soumis { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

Le paquet est prêt dans
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
mais pas encore dans la boutique d'applications Runtipi. Pour l'utiliser dès maintenant, ajoutez la boutique
d'applications GeiserX dans Runtipi, sous **Settings**, **App stores** :
https://github.com/GeiserX/runtipi-appstore

Son application CashPilotClub installe le même proxy de socket. Elle conserve les noms de service
et les dossiers de données de ses anciennes versions, de sorte qu'une mise à jour les remplace sur place.

## Autres systèmes { #other-systems }

Pour tout autre système, utilisez le `docker-compose.yml` du dépôt, comme dans
[Premiers pas](getting-started.md).
