---
source_hash: 0aca8b8904ef
---
# Boutiques d'applications { #app-stores }

Vous pouvez installer CashPilotClub depuis la boutique d'applications de plusieurs systèmes de serveur domestique.
Les paquets dotés d’un worker local installent le tableau de bord (`drumsergio/cashpilot`) et le worker
(`drumsergio/cashpilot-worker`), qui démarre et arrête les conteneurs
des services. Les modèles Unraid, l'application Umbrel et les paquets CasaOS et Runtipi installent aussi
le proxy de socket Docker de `docker-compose.yml`, de sorte que leur worker
ne détient jamais le socket Docker brut. L'application TrueNAS, la fiche Cosmos et
le paquet de la pull request ouverte sur la boutique d'applications CasaOS montent encore le socket
Docker directement dans le worker.

Quelle que soit la boutique utilisée, gardez le tableau de bord sur votre réseau local ou votre VPN. Il peut commander
le worker, et le worker pilote Docker sur l'hôte. Là où le worker détient
lui-même le socket, cela équivaut à root sur l'hôte.

## Disponible aujourd'hui { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

Unraid nécessite une licence. Si vous n'en avez pas encore, vous pouvez l'acheter via notre [lien de parrainage](https://unraid.net/pricing?via=b4de8c). Lien de parrainage : CashPilotClub peut toucher une commission, sans frais supplémentaires pour vous.

Cherchez **CashPilot** dans l'onglet Apps et installez les trois modèles :
`cashpilot` (le tableau de bord), `cashpilot-socket-proxy` et `cashpilot-worker`.

1. Installez `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`). C'est le seul conteneur qui monte `/var/run/docker.sock`, en lecture seule ; il n'a pas de réseau et embarque la politique sockguard et son empreinte dans l'image.
2. Installez `cashpilot`, puis `cashpilot-worker`. Mettez le même `CASHPILOT_API_KEY` sur les deux. Le worker et le proxy partagent le dossier hôte `/var/run/cashpilot-docker`, où le proxy sert le socket filtré et écrit `policy.digest`.

Sur une nouvelle installation, le worker isole par défaut ses apps de gains de votre réseau local par une barrière (**LAN isolation** vaut
`auto`). Réglez **Settings**, **Docker**, **Preserve user defined networks** sur
**Yes**, sinon les apps de gains restent arrêtées après chaque redémarrage jusqu'à ce que le worker les
y replace.

Une installation antérieure au proxy garde son worker sur le socket brut, car
Community Applications ne modifie jamais un conteneur installé. Pour la migrer :

1. Arrêtez `cashpilot-worker`.
2. Étiquetez ce que l'ancien worker a créé, afin que le worker puisse encore le gérer derrière
   le proxy. Ceci s'exécute une seule fois avec le socket brut, puis se termine :

   Cet exemple utilise le worker 3.x pour la migration avant la mise à jour.
   Le worker 4.0 exécute aussi cette migration. Sa commande `python -m app.owner_migrate`
   appelle `cashpilot migrate-owners`.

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
4. Modifiez `cashpilot-worker` : retirez le chemin **Docker Socket** et ajoutez, depuis le modèle actuel, le chemin **Filtered socket**, `DOCKER_HOST` et le paramètre supplémentaire `--label cashpilot.deployed-by=worker`. Ou supprimez le conteneur et réinstallez le modèle avec le même dossier **Data**. Réglez **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) sur la même version `X.Y.Z` que le proxy. Réglez le **Repository** du tableau de bord sur `drumsergio/cashpilot:X.Y.Z`.

Les modèles sur https://github.com/GeiserX/CashPilot/tree/main/unraid fixent le tableau de bord, le proxy du socket et le worker sur une version exacte. Les conteneurs installés gardent leurs tags d'image enregistrés. Pour mettre à jour :

1. Faites d'abord une sauvegarde. Suivez [Sauvegarder avant toute modification](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#back-up-before-changing-anything). La sauvegarde automatique se trouve sur le même disque que les données, elle ne remplace donc pas celle-ci. Sur Unraid, le conteneur du tableau de bord s'appelle `cashpilot` : là où une commande de sauvegarde indique `cashpilot-ui`, écrivez `cashpilot`. Là où une étape utilise `docker compose stop`, arrêtez plutôt les conteneurs sur la page **Docker**.
2. Arrêtez `cashpilot-worker`.
3. Réglez le **Repository** du tableau de bord (`drumsergio/cashpilot:X.Y.Z`) sur la version cible et cliquez sur **Apply**.
4. Modifiez `cashpilot-socket-proxy` et réglez **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) sur la version cible, puis cliquez sur **Apply**. (Si vous venez de 3.x, videz aussi **Post Arguments** `serve --config /config/sockguard.yaml` et retirez le chemin `/config` **Policy**, devenu inutile ; voir `UPGRADING.md`.)
5. Modifiez `cashpilot-worker` et réglez **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) sur la même version, puis cliquez sur **Apply**.
6. Si vous avez des workers sur d'autres hôtes, la sauvegarde les a arrêtés aussi. Mettez-les à jour et redémarrez-les : [Mettre à jour chaque worker et son proxy de socket](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#upgrade-each-worker-and-its-socket-proxy).

### TrueNAS SCALE { #truenas-scale }

CashPilotClub fait partie du train **community** de TrueNAS. Ouvrez Apps, puis Discover Apps,
et cherchez **CashPilot**.

La définition de l'application est maintenue sur
[truenas/apps](https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot) et épingle
un digest d'image exact. Les bots de TrueNAS la font passer aux nouvelles versions, elle peut donc avoir
quelques versions de retard sur le CashPilotClub le plus récent.

Aujourd'hui, son worker monte directement le socket Docker, sans proxy de socket. Le
catalogue TrueNAS a refusé un proxy pour cette seule application
([truenas/apps#6861](https://github.com/truenas/apps/pull/6861)) : il veut une conception unique de proxy de socket
pour toutes les applications du catalogue qui utilisent le socket Docker. En attendant qu'elle existe,
installez avec Docker Compose si vous voulez le proxy
([Premiers pas](getting-started.md)).

### Cosmos { #cosmos }

CashPilotClub est dans le market ServApps de Cosmos sous le nom **CashPilot**.
La fiche se trouve dans le dépôt propre au market, sur
[cosmos-servapps-official](https://github.com/azukaar/cosmos-servapps-official/tree/master/servapps/CashPilot),
et elle est aujourd'hui en retard sur nos autres installations :

- Elle exécute `drumsergio/cashpilot:latest` et `drumsergio/cashpilot-worker:latest`,
  de sorte qu'une installation reçoit le build vers lequel ces tags pointent à ce moment-là.
- Elle monte `/var/run/docker.sock` directement dans le worker, sans proxy
  de socket. Le worker y détient root sur l'hôte.

Une pull request qui ajoute le proxy de socket et épingle les tags d'image est en attente
de validation ([cosmos-servapps-official#357](https://github.com/azukaar/cosmos-servapps-official/pull/357)).
En attendant sa fusion, installez plutôt avec Docker Compose
([Premiers pas](getting-started.md)).

### Umbrel { #umbrel }

Ajoutez la boutique d'applications communautaire GeiserX dans umbrelOS : ouvrez l'App Store, cliquez sur
le menu **⋯**, sélectionnez **Community App Stores**, et collez
https://github.com/GeiserX/umbrel-app-store

Installez ensuite CashPilotClub depuis cette boutique. Cela installe le tableau de bord, le proxy de socket
Docker et un worker nommé `umbrel`, ce qui vous permet de déployer des apps de gains sur
l'Umbrel lui-même. Seul le proxy monte le socket Docker d'umbrelOS, en lecture seule, et
une barrière isole les apps de gains de votre réseau local et de l'Umbrel. Umbrel met à jour le
worker en même temps que l'application. Des workers sur d'autres machines peuvent rejoindre le parc depuis la
page Parc.

Au premier lancement, utilisez le mot de passe affiché par Umbrel comme jeton de configuration
de CashPilotClub. Choisissez ensuite votre propre mot de passe propriétaire CashPilotClub.

Avant de désinstaller l'application, supprimez chaque app de gains depuis le tableau de bord.
umbrelOS désinstalle une application sans étape qui pourrait supprimer les apps de gains ; elles
continueraient donc de tourner sans le worker qui maintient leur barrière en place.
[Supprimer complètement CashPilotClub](uninstall.md#umbrel) supprime celles qui restent.

## En attente de validation { #waiting-for-review }

### CasaOS { #casaos }

Une pull request vers la boutique d'applications CasaOS est ouverte :
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

En attendant sa fusion, installez-le comme application personnalisée : dans CasaOS, choisissez App Store,
puis Custom Install, puis Import, et collez le contenu de
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Utilisez CasaOS 0.4.5 ou plus récent.

Le fichier épingle le tableau de bord, le proxy de socket et le worker sur la même version
exacte. Gardez les trois tags alignés. L'image du proxy inclut la politique
destinée à ce worker.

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
