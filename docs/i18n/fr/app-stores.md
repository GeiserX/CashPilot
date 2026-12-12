---
source_hash: 07950ab5fb39
---
# Boutiques d'applications { #app-stores }

Vous pouvez installer CashPilot depuis la boutique d'applications de plusieurs systèmes de serveur domestique.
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

Cherchez **CashPilot** dans l'onglet Apps et installez les trois modèles :
`cashpilot` (le tableau de bord), `cashpilot-socket-proxy` et `cashpilot-worker`.

Laissez le dossier **Policy** du proxy à sa valeur par défaut,
`/mnt/user/appdata/cashpilot-socket-proxy`. Les commandes ci-dessous, la présentation
du modèle et les étapes de mise à jour du worker utilisent toutes ce dossier. Dans un autre dossier,
le proxy ne trouve aucune politique et ne sert aucun socket.

1. Écrivez la politique du proxy depuis le terminal Unraid. La commande se trouve dans la
   présentation du modèle `cashpilot-socket-proxy`. Elle écrit
   `/mnt/user/appdata/cashpilot-socket-proxy/sockguard.yaml.new` à partir de
   l'image du worker et affiche l'empreinte de la politique. Si la commande échoue,
   arrêtez-vous ici. Une fois qu'elle a réussi, mettez le fichier en place.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```
2. Installez `cashpilot-socket-proxy`. C'est le seul conteneur qui monte
   `/var/run/docker.sock`, en lecture seule, et il n'a aucun réseau.
3. Installez `cashpilot`, puis `cashpilot-worker`. Définissez la même
   `CASHPILOT_API_KEY` sur les deux, et saisissez l'empreinte dans le champ
   **Proxy policy fingerprint** du worker. Le worker et le proxy partagent le dossier
   de l'hôte `/var/run/cashpilot-docker`, où le proxy sert le socket
   filtré.

Par défaut, le worker isole ses apps de gains de votre réseau local par une barrière (**LAN isolation** vaut
`auto`). Réglez **Settings**, **Docker**, **Preserve user defined networks** sur
**Yes**, sinon les apps de gains restent arrêtées après chaque redémarrage jusqu'à ce que le worker les
y replace.

Une installation antérieure au proxy garde son worker sur le socket brut, car
Community Applications ne modifie jamais un conteneur installé. Pour la migrer :

1. Arrêtez `cashpilot-worker`.
2. Étiquetez ce que l'ancien worker a créé, afin que le worker puisse encore le gérer derrière
   le proxy. Ceci s'exécute une seule fois avec le socket brut, puis se termine :

   Remplacez `X.Y.Z` par la version indiquée dans le modèle actuel du worker.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:X.Y.Z -m app.owner_migrate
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
4. Modifiez `cashpilot-worker` : supprimez le chemin **Docker Socket**, et ajoutez le
   chemin **Filtered socket**, `DOCKER_HOST`, l'empreinte et le paramètre supplémentaire
   `--label cashpilot.deployed-by=worker` du modèle
   actuel. Ou supprimez le conteneur et réinstallez le modèle avec le
   même dossier **Data**.
   Réglez **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) sur la même version `X.Y.Z` que celle utilisée pour la stratégie.
   Réglez **Repository** du tableau de bord sur `drumsergio/cashpilot:X.Y.Z`.

Les modèles de https://github.com/GeiserX/CashPilot/tree/main/unraid fixent une version précise du tableau de bord et du worker. Les conteneurs installés conservent leurs tags d’image. Pour mettre à niveau, arrêtez d’abord le worker et relevez dans le modèle actuel du proxy la commande de stratégie qui correspond à la version cible.

1. Relancez la commande de politique. Elle supprime tout fichier candidat d'une exécution précédente
   avant d'en écrire un nouveau. Si la commande échoue, arrêtez-vous ici.
2. Comparez les deux fichiers et lisez ce qui change :

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && diff 'sockguard.yaml' 'sockguard.yaml.new'
   ```

3. Après avoir examiné le diff, exécutez séparément cette commande pour mettre le nouveau fichier
   en place.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```

   Après avoir activé la stratégie, redémarrez `cashpilot-socket-proxy`. Modifiez le worker en une seule fois. Réglez **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) sur la version cible et **Proxy policy fingerprint** sur la nouvelle empreinte. Réglez **Repository** (`drumsergio/cashpilot:X.Y.Z`) du tableau de bord sur la même version.

### TrueNAS SCALE { #truenas-scale }

CashPilot fait partie du train **community** de TrueNAS. Ouvrez Apps, puis Discover Apps,
et cherchez **CashPilot**.

La définition de l'application est maintenue sur
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot et épingle
un digest d'image exact. Les bots de TrueNAS la font passer aux nouvelles versions, elle peut donc avoir
quelques versions de retard sur le CashPilot le plus récent.

### Umbrel { #umbrel }

Ajoutez la boutique d'applications communautaire GeiserX dans umbrelOS : ouvrez l'App Store, cliquez sur
le menu **⋯**, sélectionnez **Community App Stores**, et collez
https://github.com/GeiserX/umbrel-app-store

Installez ensuite CashPilot depuis cette boutique. Il installe uniquement le tableau de bord,
via la passerelle d’applications d’Umbrel. Au premier lancement, utilisez le mot de passe
qu'Umbrel affiche comme jeton de configuration de CashPilot. Choisissez ensuite votre propre mot de passe
propriétaire CashPilot. Pour exécuter des apps de gains, connectez depuis la page Parc un worker hébergé
sur une autre machine Linux ou une machine virtuelle.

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

## Préparé, pas encore soumis { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

Le paquet est prêt dans
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
mais pas encore dans la boutique d'applications Runtipi. Pour l'utiliser dès maintenant, ajoutez la boutique
d'applications GeiserX dans Runtipi, sous **Settings**, **App stores** :
https://github.com/GeiserX/runtipi-appstore

Son application CashPilot installe le même proxy de socket. Elle conserve les noms de service
et les dossiers de données de ses anciennes versions, de sorte qu'une mise à jour les remplace sur place.

## Autres systèmes { #other-systems }

Pour tout autre système, utilisez le `docker-compose.yml` du dépôt, comme dans
[Premiers pas](getting-started.md).
