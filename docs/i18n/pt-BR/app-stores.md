---
source_hash: 07950ab5fb39
---
# Lojas de apps { #app-stores }

Você pode instalar o CashPilot pela loja de apps de vários sistemas de servidor doméstico.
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

Pesquise **CashPilot** na aba Apps e instale três templates:
`cashpilot` (o painel), `cashpilot-socket-proxy` e `cashpilot-worker`.

Mantenha a pasta **Policy** do proxy no valor padrão,
`/mnt/user/appdata/cashpilot-socket-proxy`. Os comandos abaixo, a visão geral do
template e os passos de atualização do worker usam todos essa pasta. Em outra pasta,
o proxy não encontra nenhuma política e não serve nenhum socket.

1. Escreva a política do proxy pelo terminal do Unraid. O comando está na
   visão geral do template `cashpilot-socket-proxy`. Ele escreve
   `/mnt/user/appdata/cashpilot-socket-proxy/sockguard.yaml.new` a partir da
   imagem do worker e mostra a impressão digital da política. Se o comando falhar,
   pare aqui. Depois que ele der certo, mova o arquivo para o lugar.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```
2. Instale o `cashpilot-socket-proxy`. Ele é o único contêiner que monta
   `/var/run/docker.sock`, somente leitura, e não tem rede.
3. Instale o `cashpilot`, depois o `cashpilot-worker`. Defina a mesma
   `CASHPILOT_API_KEY` nos dois e coloque a impressão digital no campo
   **Proxy policy fingerprint** do worker. O worker e o proxy compartilham a pasta
   do host `/var/run/cashpilot-docker`, onde o proxy serve o socket
   filtrado.

Por padrão, o worker coloca uma barreira entre os apps de renda dele e a sua LAN (**LAN isolation** é
`auto`). Defina **Settings**, **Docker**, **Preserve user defined networks** como
**Yes**, senão os apps de renda ficam parados após cada reinicialização até o worker
movê-los de volta.

Uma instalação anterior ao proxy mantém o worker no socket bruto, porque o
Community Applications nunca altera um contêiner instalado. Para migrá-la:

1. Pare o `cashpilot-worker`.
2. Rotule o que o worker antigo criou, para que o worker ainda consiga gerenciar isso
   por trás do proxy. Isto roda uma vez com o socket bruto e encerra:

   Substitua `X.Y.Z` pela versão indicada no modelo atual do worker.

   ```sh
   docker run --rm --pull always --network none --user 0:0 --cap-drop ALL \
     --security-opt no-new-privileges:true \
     -v '/var/run/docker.sock:/var/run/docker.sock' \
     -v '/mnt/user/appdata/cashpilot-migrate:/state' \
     --entrypoint python drumsergio/cashpilot-worker:X.Y.Z -m app.owner_migrate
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
4. Edite o `cashpilot-worker`: remova o caminho **Docker Socket** e adicione o
   caminho **Filtered socket**, `DOCKER_HOST`, a impressão digital e o parâmetro extra
   `--label cashpilot.deployed-by=worker` do template
   atual. Ou remova o contêiner e instale o template de novo com a
   mesma pasta **Data**.
   Defina **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) com a mesma versão `X.Y.Z` usada na política.
   Configure **Repository** do painel com `drumsergio/cashpilot:X.Y.Z`.

Os modelos em https://github.com/GeiserX/CashPilot/tree/main/unraid fixam uma versão exata do painel e do worker. Os contêineres instalados mantêm as tags de imagem salvas. Para atualizar, pare primeiro o worker e obtenha no modelo atual do proxy o comando da política para a versão de destino.

1. Rode o comando da política de novo. Ele remove qualquer candidato de uma execução anterior
   antes de escrever um novo. Se o comando falhar, pare aqui.
2. Compare os dois arquivos e leia o que muda:

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && diff 'sockguard.yaml' 'sockguard.yaml.new'
   ```

3. Depois de revisar o diff, rode este comando separadamente para mover o novo arquivo
   para o lugar.

   ```sh
   cd '/mnt/user/appdata/cashpilot-socket-proxy' && [ -f 'sockguard.yaml.new' ] && [ -s 'sockguard.yaml.new' ] && mv -f 'sockguard.yaml.new' 'sockguard.yaml'
   ```

   Depois de ativar a política, reinicie `cashpilot-socket-proxy`. Em uma única edição do worker, ajuste **Repository** (`drumsergio/cashpilot-worker:X.Y.Z`) para a versão de destino e **Proxy policy fingerprint** para a nova impressão digital. Configure **Repository** (`drumsergio/cashpilot:X.Y.Z`) do painel com a mesma versão.

### TrueNAS SCALE { #truenas-scale }

O CashPilot está no train **community** do TrueNAS. Abra Apps, depois Discover Apps,
e pesquise **CashPilot**.

A definição do app é mantida em
https://github.com/truenas/apps/tree/master/ix-dev/community/cashpilot e fixa
um digest de imagem exato. Os próprios bots do TrueNAS a atualizam para as novas versões, então ela pode
estar algumas versões atrás do CashPilot mais recente.

### Umbrel { #umbrel }

Adicione a loja de apps da comunidade GeiserX no umbrelOS: abra a App Store, clique
no menu **⋯**, selecione **Community App Stores** e cole
https://github.com/GeiserX/umbrel-app-store

Depois, instale o CashPilot por essa loja. Ele instala apenas o painel,
pelo gateway de aplicativos do Umbrel. Ao abrir pela primeira vez, use a senha que
o Umbrel mostra como token de configuração do CashPilot. Depois, escolha sua própria senha
de proprietário do CashPilot. Para executar apps de renda, conecte pela página Frota um worker em uma máquina Linux separada
ou em uma máquina virtual.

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

## Preparados, ainda não enviados { #prepared-not-yet-submitted }

### Runtipi { #runtipi }

O pacote está pronto em
https://github.com/GeiserX/CashPilot/tree/main/contrib/app-stores/runtipi/cashpilot
mas ainda não está na loja de apps do Runtipi. Para usá-lo agora, adicione a loja de apps
GeiserX no Runtipi, em **Settings**, **App stores**:
https://github.com/GeiserX/runtipi-appstore

O app CashPilot dessa loja instala o mesmo socket proxy. Ele mantém os nomes de serviço
e as pastas de dados das versões anteriores, então uma atualização os substitui no mesmo lugar.

## Outros sistemas { #other-systems }

Para qualquer outro sistema, use o `docker-compose.yml` do repositório, como em
[Primeiros passos](getting-started.md).
