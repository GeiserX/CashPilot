---
source_hash: 66d4fbfd102f
---
# Lojas de apps { #app-stores }

Você pode instalar o CashPilotClub pela loja de apps de vários sistemas de servidor doméstico.
Os pacotes com worker local instalam o painel (`drumsergio/cashpilot`) e o worker
(`drumsergio/cashpilot-worker`), que inicia e para os contêineres
dos serviços. Os templates do Unraid e os pacotes de CasaOS e Runtipi também
instalam o socket proxy do Docker a partir do `docker-compose.yml`, então o worker deles
nunca segura o socket bruto do Docker. O app do TrueNAS e
o pacote no pull request aberto na loja de apps do CasaOS ainda montam o socket
do Docker diretamente no worker.

Seja qual for a loja que você usar, mantenha o painel na sua LAN ou VPN. Ele pode comandar
o worker, e o worker controla o Docker no host. Quando o próprio worker segura
o socket, isso equivale a root no host.

## Disponíveis hoje { #listed-today }

### Unraid Community Applications { #unraid-community-applications }

O Unraid precisa de uma licença. Se você ainda não tem uma, pode comprá-la pelo nosso [link de indicação](https://unraid.net/pricing?via=b4de8c). Link de indicação: o CashPilotClub recebe 10% do valor da licença, sem custo extra para você.

Pesquise **CashPilotClub** na aba Apps e instale três templates:
`cashpilot` (o painel), `cashpilot-socket-proxy` e `cashpilot-worker`.

1. Instale `cashpilot-socket-proxy` (`drumsergio/cashpilot-socket-proxy`). Ele é o único contêiner que monta `/var/run/docker.sock`, somente leitura, não tem rede e já traz na imagem a política do sockguard e o digest dela.
2. Instale `cashpilot` e depois `cashpilot-worker`. Defina o mesmo `CASHPILOT_API_KEY` nos dois. O worker e o proxy compartilham a pasta do host `/var/run/cashpilot-docker`, onde o proxy serve o socket filtrado e grava `policy.digest`.

Por padrão, o worker coloca uma barreira entre os apps de renda dele e a sua LAN (**LAN isolation** é
`auto`). Defina **Settings**, **Docker**, **Preserve user defined networks** como
**Yes**, senão os apps de renda ficam parados após cada reinicialização até o worker
movê-los de volta.

Uma instalação anterior ao proxy mantém o worker no socket bruto, porque o
Community Applications nunca altera um contêiner instalado. Para migrá-la:

1. Pare o `cashpilot-worker`.
2. Rotule o que o worker antigo criou, para que o worker ainda consiga gerenciar isso
   por trás do proxy. Isto roda uma vez com o socket bruto e encerra:

   Esta etapa usa o migrador da 3.x, então usa a tag `3` do worker (a versão 3.x mais recente). As imagens 4.x do worker não o incluem.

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

1. Pare `cashpilot-worker`.
2. Edite `cashpilot-socket-proxy`, defina **Repository** (`drumsergio/cashpilot-socket-proxy:X.Y.Z`) com a versão de destino e clique em **Apply**. Se estiver vindo da 3.x, limpe também **Post Arguments** (`serve --config /config/sockguard.yaml`) e remova o caminho `/config` **Policy**, que não é mais usado. Os passos estão no UPGRADING.md: https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md#unraid-saved-cashpilot-socket-proxy-template
3. Edite `cashpilot-worker`, defina **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) com a mesma versão e clique em **Apply**.
4. Defina o **Repository** do painel (`drumsergio/cashpilot:X.Y.Z`) com a mesma versão e clique em **Apply**.

### TrueNAS SCALE { #truenas-scale }

O CashPilotClub está no train **community** do TrueNAS. Abra Apps, depois Discover Apps,
e pesquise **CashPilotClub**.

A definição do app é mantida em
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot e fixa
um digest de imagem exato. Os próprios bots do TrueNAS a atualizam para as novas versões, então ela pode
estar algumas versões atrás do CashPilotClub mais recente.

## Aguardando revisão { #waiting-for-review }

### CasaOS { #casaos }

Há um pull request aberto na loja de apps do CasaOS:
https://github.com/IceWhaleTech/CasaOS-AppStore/pull/1088

Até ele ser aceito, instale como app personalizado: no CasaOS, escolha App Store,
depois Custom Install, depois Import, e cole o conteúdo de
https://github.com/GeiserX/CashPilot/blob/main/contrib/app-stores/casaos/CashPilot/docker-compose.yml

É preciso o CasaOS 0.4.5 ou mais recente: a partir dessa versão, o gerenciador de apps dele é baseado no
Docker Compose 2.23, que lê do arquivo a política do socket proxy.
As versões mais antigas a descartam, e aí o worker não consegue alcançar o Docker.

Esse arquivo fixa uma versão exata. Antes de importá-lo, defina as duas tags de imagem
(`drumsergio/cashpilot` e `drumsergio/cashpilot-worker`) com a versão
mais recente de https://github.com/GeiserX/CashPilot/releases. A política do proxy
no arquivo segue a `main`; se a página de status do worker disser que a política dele está
desatualizada, importe o arquivo de novo.

### Umbrel { #umbrel }

https://github.com/getumbrel/umbrel-apps/pull/6469

O pacote CashPilotClub para Umbrel instala o painel pelo gateway de aplicativos do Umbrel. Ao abrir pela primeira vez, use a senha exibida pelo Umbrel como token de configuração do CashPilotClub. Escolha sua própria senha de proprietário. Para executar serviços, conecte pela página Frota um worker em uma máquina Linux separada ou máquina virtual.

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
