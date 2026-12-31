---
source_hash: 0aca8b8904ef
---
# Lojas de apps { #app-stores }

Você pode instalar o CashPilotClub pela loja de apps de vários sistemas de servidor doméstico.
Os pacotes com worker local instalam o painel (`drumsergio/cashpilot`) e o worker
(`drumsergio/cashpilot-worker`), que inicia e para os contêineres
dos serviços. Os templates do Unraid, o app do Umbrel e os pacotes de CasaOS e Runtipi
também instalam o socket proxy do Docker a partir do `docker-compose.yml`, então o worker deles
nunca segura o socket bruto do Docker. O app do TrueNAS, a listagem do Cosmos e
o pacote no pull request aberto na loja de apps do CasaOS ainda montam o socket
do Docker diretamente no worker.

Seja qual for a loja que você usar, mantenha o painel na sua LAN ou VPN. Ele pode comandar
o worker, e o worker controla o Docker no host. Quando o próprio worker segura
o socket, isso equivale a root no host.

## Disponíveis hoje { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

O Unraid precisa de uma licença. Se você ainda não tem uma, pode comprá-la pelo nosso [link de indicação](https://unraid.net/pricing?via=b4de8c). Link de indicação: o CashPilotClub pode receber uma comissão, sem custo adicional para você.

Pesquise **CashPilot** na aba Apps e instale três templates:
`cashpilot` (o painel), `cashpilot-socket-proxy` e `cashpilot-worker`.

1. Instale `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`). Ele é o único contêiner que monta `/var/run/docker.sock`, somente leitura, não tem rede e já traz na imagem a política do sockguard e o digest dela.
2. Instale `cashpilot` e depois `cashpilot-worker`. Defina o mesmo `CASHPILOT_API_KEY` nos dois. O worker e o proxy compartilham a pasta do host `/var/run/cashpilot-docker`, onde o proxy serve o socket filtrado e grava `policy.digest`.

Em uma instalação nova, o worker coloca por padrão uma barreira entre os apps de renda dele e a sua LAN (**LAN isolation** é
`auto`). Defina **Settings**, **Docker**, **Preserve user defined networks** como
**Yes**, senão os apps de renda ficam parados após cada reinicialização até o worker
movê-los de volta.

Uma instalação anterior ao proxy mantém o worker no socket bruto, porque o
Community Applications nunca altera um contêiner instalado. Para migrá-la:

1. Pare o `cashpilot-worker`.
2. Rotule o que o worker antigo criou, para que o worker ainda consiga gerenciar isso
   por trás do proxy. Isto roda uma vez com o socket bruto e encerra:

   Este exemplo usa o worker 3.x para a migração antes da atualização.
   O worker 4.0 também executa esta migração. O comando `python -m app.owner_migrate`
   dele chama `cashpilot migrate-owners`.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:3 -m app.owner_migrate
   ```

   Ele guarda uma cópia de cada volume que move como `<volume>-pre-isolation`.
   Confira se deu certo: `echo $?` logo depois dele precisa mostrar `0`. Se
   mostrar qualquer outra coisa, leia a saída do comando, corrija a causa e rode o
   mesmo comando de novo. Cada passo é registrado na pasta `cashpilot-migrate`,
   então uma nova execução termina o que a execução que falhou começou. Não instale
   o proxy até o comando encerrar com `0`.

   Depois, leia a última linha da saída dele. *Migration complete* significa que o
   worker consegue gerenciar tudo por trás do proxy. *Migration done, with N
   thing(s) left as they were* significa que o comando encontrou algo que não conseguiu
   mover, como um volume ou uma rede que um contêiner não implantado pelo worker
   também usa. As linhas acima dela nomeiam cada item e o comando que
   o libera. Rode esses comandos e a migração de novo, até a última linha
   dizer *Migration complete*. Um item que você deixar como estava continua funcionando, mas
   o worker não consegue gerenciá-lo por trás do proxy.
3. Instale o `cashpilot-socket-proxy` como acima.
4. Edite `cashpilot-worker`: remova o caminho **Docker Socket** e adicione, a partir do template atual, o caminho **Filtered socket**, `DOCKER_HOST` e o parâmetro extra `--label cashpilot.deployed-by=worker`. Ou remova o contêiner e instale o template de novo com a mesma pasta **Data**. Defina **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) com a mesma versão `X.Y.Z` do proxy. Defina o **Repository** do painel como `drumsergio/cashpilot:X.Y.Z`.

Os templates em https://github.com/GeiserX/CashPilot/tree/main/unraid fixam o painel, o proxy do socket e o worker em uma versão exata. Os contêineres instalados mantêm as tags de imagem salvas. Para atualizar:

1. Faça um backup primeiro. Siga [Faça backup antes de mudar qualquer coisa](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#back-up-before-changing-anything). O backup automático fica no mesmo disco que os dados, então não substitui este. No Unraid, o contêiner do painel se chama `cashpilot`: onde um comando de backup disser `cashpilot-ui`, escreva `cashpilot`. Onde um passo usar `docker compose stop`, pare os contêineres na página **Docker** em vez disso.
2. Pare `cashpilot-worker`.
3. Defina o **Repository** do painel (`drumsergio/cashpilot:X.Y.Z`) com a versão de destino e clique em **Apply**.
4. Edite `cashpilot-socket-proxy`, defina **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) com a versão de destino e clique em **Apply**. (Se estiver vindo da 3.x, limpe também **Post Arguments** `serve --config /config/sockguard.yaml` e remova o caminho `/config` **Policy**, que não é mais usado; veja `UPGRADING.md`.)
5. Edite `cashpilot-worker`, defina **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) com a mesma versão e clique em **Apply**.
6. Se você tem workers em outros hosts, o backup também os parou. Atualize-os e inicie-os de novo: [Atualizar cada worker e seu proxy de socket](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#upgrade-each-worker-and-its-socket-proxy).

### TrueNAS SCALE { #truenas-scale }

O CashPilotClub está no train **community** do TrueNAS. Abra Apps, depois Discover Apps,
e pesquise **CashPilot**.

A definição do app é mantida em
[truenas/apps](https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot) e fixa
um digest de imagem exato. Os próprios bots do TrueNAS a atualizam para as novas versões, então ela pode
estar algumas versões atrás do CashPilotClub mais recente.

Hoje o worker dele monta o socket do Docker diretamente, sem socket proxy. O
catálogo do TrueNAS recusou um proxy só para este app
([truenas/apps#6861](https://github.com/truenas/apps/pull/6861)): ele quer um único projeto de socket proxy
para todos os apps do catálogo que usam o socket do Docker. Até isso existir,
instale com o Docker Compose se você quiser o proxy
([Primeiros passos](getting-started.md)).

### Cosmos { #cosmos }

O CashPilotClub está no market de ServApps do Cosmos com o nome **CashPilot**.
A listagem fica no repositório do próprio market, em
[cosmos-servapps-official](https://github.com/azukaar/cosmos-servapps-official/tree/master/servapps/CashPilot),
e hoje está atrás das nossas outras formas de instalação:

- Ela roda `drumsergio/cashpilot:latest` e `drumsergio/cashpilot-worker:latest`,
  então uma instalação recebe o build para o qual essas tags apontarem no momento.
- Ela monta `/var/run/docker.sock` diretamente no worker, sem socket
  proxy. Nesse caso, o worker tem root no host.

Um pull request que adiciona o socket proxy e fixa as tags de imagem está aguardando
revisão ([cosmos-servapps-official#357](https://github.com/azukaar/cosmos-servapps-official/pull/357)).
Até ele ser aceito, instale com o Docker Compose
em vez disso ([Primeiros passos](getting-started.md)).

### Umbrel { #umbrel }

Adicione a loja de apps da comunidade GeiserX no umbrelOS: abra a App Store, clique
no menu **⋯**, selecione **Community App Stores** e cole
https://github.com/GeiserX/umbrel-app-store

Depois, instale o CashPilotClub por essa loja. Ela instala o painel, o socket
proxy do Docker e um worker chamado `umbrel`, então você pode implantar apps de renda no
próprio Umbrel. Só o proxy monta o socket do Docker do umbrelOS, somente leitura, e
uma barreira separa os apps de renda da sua LAN e do Umbrel. O Umbrel atualiza o
worker junto com o app. Workers em outras máquinas podem entrar pela
página Frota.

Ao abrir pela primeira vez, use a senha que o Umbrel mostra como token de configuração
do CashPilotClub. Depois, escolha sua própria senha de proprietário do CashPilotClub.

Antes de desinstalar o app, remova cada app de renda pelo painel.
O umbrelOS desinstala um app sem uma etapa que possa remover os apps de renda, então
eles continuariam rodando sem o worker que mantém a barreira deles no lugar.
[Remover o CashPilotClub completamente](uninstall.md#umbrel) remove os que tiverem sobrado.

## Aguardando revisão { #waiting-for-review }

### CasaOS { #casaos }

Há um pull request aberto na loja de apps do CasaOS:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Até ele ser aceito, instale como app personalizado: no CasaOS, escolha App Store,
depois Custom Install, depois Import, e cole o conteúdo de
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

Use o CasaOS 0.4.5 ou mais recente.

O arquivo fixa o painel, o socket proxy e o worker na mesma versão
exata. Mantenha as três tags juntas. A imagem do proxy inclui a política
para esse worker.

## Preparados, ainda não enviados { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

O pacote está pronto em
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
mas ainda não está na loja de apps do Runtipi. Para usá-lo agora, adicione a loja de apps
GeiserX no Runtipi, em **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

O app CashPilotClub dessa loja instala o mesmo socket proxy. Ele mantém os nomes de serviço
e as pastas de dados das versões anteriores, então uma atualização os substitui no mesmo lugar.

## Outros sistemas { #other-systems }

Para qualquer outro sistema, use o `docker-compose.yml` do repositório, como em
[Primeiros passos](getting-started.md).
