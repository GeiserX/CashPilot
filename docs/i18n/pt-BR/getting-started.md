---
source_hash: c17df10d4c59
---
# Primeiros passos { #getting-started }

## Pré-requisitos { #prerequisites }

- **Docker** com o **plugin Compose v2, versão 2.24.0 ou mais recente**. Verifique
  com `docker compose version`. Versões mais antigas param nas linhas que tornam o
  arquivo `.env` opcional. Se você tem uma versão de 2.20.1 a 2.23.3, por exemplo em um
  NAS Synology, use [o arquivo para versões mais antigas](older-docker-compose.md).
  O Docker Desktop já inclui o plugin. Em um Docker
  Engine puro no Linux, instale-o pelo repositório de pacotes do Docker
  (<https://docs.docker.com/compose/install/linux/>). No macOS com Colima,
  instale-o com o Homebrew e vincule-o como plugin do Docker:

    ```sh
    brew install docker-compose
    mkdir -p ~/.docker/cli-plugins
    ln -sfn "$(brew --prefix)/opt/docker-compose/bin/docker-compose" ~/.docker/cli-plugins/docker-compose
    ```

- Um host Linux, macOS ou Windows (amd64 ou arm64)
- Pelo menos 1 GB de RAM livre para o CashPilot Club e os serviços que ele gerencia
- **Um CashPilot Club por host Docker.** Veja o aviso abaixo.

!!! warning "Um CashPilot Club por host Docker"
    Não execute duas instalações do CashPilot Club no mesmo host Docker. Os arquivos compose
    usam nomes de contêiner fixos (`cashpilot-ui`, `cashpilot-worker`,
    `cashpilot-socket-proxy`), então uma segunda cópia do arquivo falha por um
    conflito de nomes. Se você renomeá-los para contornar isso, as duas instalações continuam
    compartilhando o host. Cada worker gerencia todos os contêineres que têm
    os rótulos do CashPilot Club, não importa qual instalação os criou. Assim, cada painel lista,
    para e substitui os apps de renda da outra. As duas também compartilham a
    rede `cashpilot-isolated`, os nomes dos apps de renda (`cashpilot-<service>`),
    as portas do host e volumes como `mysterium-data`. Para uma segunda
    instalação, use outro host ou outra VM. Para executar apps de renda em mais servidores, adicione
    workers a um único painel ([Frota](fleet.md)).

## Início rápido { #quick-start }

### 1. Baixe o arquivo compose e inicie { #1-fetch-the-compose-file-and-launch }

Execute o [comando de instalação com verificação do Docker](https://github.com/GeiserX/CashPilot#quick-start) no Bash. Ele cria a pasta `cashpilot` e inicia o aplicativo. Execute os próximos comandos do Compose nessa pasta.

Isso inicia três contêineres de longa duração.

| Contêiner | Porta | Função |
|-----------|-------|--------|
| **cashpilot-ui** | 8080 (8443 opcional) | Painel web, coleta de ganhos, catálogo de serviços. A porta 8443 é a [porta da frota](fleet.md#the-fleet-port), opcional (descomente-a no `docker-compose.yml` para máquinas remotas): somente TLS, nunca o painel |
| **cashpilot-worker** | 8081 | Agente Docker que implanta e monitora os contêineres dos serviços |
| **cashpilot-socket-proxy** | nenhuma | Mantém o socket do Docker e entrega ao worker uma cópia filtrada ([Padrões de segurança](security-defaults.md)) |

### 2. Abra o painel { #2-open-the-dashboard }

Acesse [http://localhost:8080](http://localhost:8080) no seu navegador. Como ainda não existe nenhuma conta, você cai na página de boas-vindas, que cria a conta do proprietário.

Em um servidor sem interface gráfica, o painel escuta apenas no loopback do servidor. Primeiro abra um túnel a partir do seu próprio computador e depois acesse `http://localhost:8080` nele: `ssh -L 8080:localhost:8080 <your-server>`.

!!! tip "A porta 8080 já está em uso?"
    Escolha outra porta do host em um arquivo `.env` ao lado do `docker-compose.yml`,
    em vez de editar o arquivo compose:

    ```bash
    printf '\nCASHPILOT_UI_PORT=8088\n' >> .env
    docker compose up -d
    ```

    Depois abra `http://localhost:8088`. Mantenha o valor no `.env`, porque a
    atualização pelo app lê esse arquivo, e não o seu shell. (O `printf` começa com uma
    quebra de linha para que a linha nunca se junte à última de um `.env` existente.)

    A variável precisa de um `docker-compose.yml` cuja linha `ports:` seja
    `${CASHPILOT_UI_PORT:-8080}:8080`. O arquivo da v1.61 e anteriores fixa
    `8080:8080` e a ignora. Baixe o arquivo atual ou
    mantenha o seu próprio mapeamento de porta editado: a atualização pelo app também o aceita.

Para outro dispositivo na sua rede, veja [Vincular o painel a um endereço da
LAN](configuration.md#bind-the-dashboard-to-a-lan-address) ou
[HTTPS do painel com Caddy ou nginx](configuration.md#dashboard-https-with-caddy-or-nginx).

!!! warning "Token de configuração inicial obrigatório"
    Na primeira inicialização, o CashPilot Club gera um token de configuração de uso único e o imprime nos logs do contêiner **cashpilot-ui**:

    ```bash
    docker compose logs cashpilot-ui
    ```

    Procure uma linha como esta:

    ```
    Setup token to create the owner account: <token>  (first run: ...)
    ```

    Para imprimir somente essa linha: `docker compose logs cashpilot-ui | grep "Setup token"`.

    Copie esse token no campo **Setup token** (Token de configuração) da etapa **Owner account** (Conta do proprietário) da página de boas-vindas, junto com um nome de usuário e uma senha, para criar a primeira conta (a do proprietário). Ele só aparece nos logs, nunca em uma URL, e é descartado para sempre assim que a conta do proprietário existe.

### 3. Explore o catálogo de serviços { #3-browse-the-service-catalog }

A página **Catalog** (Catálogo) lista cada serviço com suas plataformas e o que ele exige (IP residencial, GPU). Filtre por categoria (Bandwidth, DePIN, Storage, Compute, Mining, Sensors) ou pesquise pelo nome. **Add** (Adicionar) abre o assistente de configuração nesse serviço, **Details** (Detalhes) mostra a descrição, os pagamentos e o risco de implantação, e os serviços que não rodam no Docker ganham um link **Visit** (Visitar) no lugar.

Dois tipos de serviço merecem um olhar mais atento antes: os que só pagam depois que você bloqueia um stake de tokens, como Anyone Protocol, Sia e Flux, e os relays que publicam o seu IP, o que pode reduzir o que os apps de largura de banda residencial pagam a você. Veja [Verifique duas coisas antes de implantar](guides/index.md).

### 4. Adicione serviços com o assistente { #4-add-services-with-the-wizard }

Depois que a conta do proprietário existe, **Add services** (Adicionar serviços) abre o assistente de configuração; mais tarde, o botão **+ Add service** (+ Adicionar serviço) na barra superior o abre de novo. Escolha as categorias e depois os serviços. Para cada serviço, o assistente mostra um link **Sign Up** (Cadastrar-se), pede apenas as credenciais de que esse serviço precisa (e-mail e senha, token de API etc.) e deixa você escolher os workers em que ele vai rodar. Clique em **Deploy** (Implantar) e o CashPilot Club baixa a imagem, cria o contêiner e passa a monitorá-lo.

### 5. Acompanhe no painel { #5-watch-it-on-the-dashboard }

O painel mostra cada serviço implantado com seu status e saldo, e a página **Fleet** (Frota) mostra todos os workers.

## Como funciona { #how-it-works }

```mermaid
graph LR
    A[User] -->|Browse & Configure| B[CashPilot Club UI<br>Port 8080]
    B -->|Deploy Commands| C[CashPilot Club Worker<br>Port 8081]
    C -->|Docker API| D[Service Containers]
    D -->|Health & Status| C
    C -->|Heartbeat| B
    B -->|Collect Earnings| E[Service APIs]
    E -->|Balance Data| B
```

1. **Você configura** os serviços pela interface web -- escolhe um serviço, informa as credenciais, clica em implantar.
2. **A UI envia** a especificação do contêiner (imagem, variáveis de ambiente, volumes) ao worker pela API REST.
3. **O worker cria** o contêiner Docker e começa a monitorar a saúde dele.
4. **O worker informa** o status do contêiner à UI a cada 60 segundos por meio de sinais de vida.
5. **A UI coleta** os ganhos das APIs dos serviços em um intervalo configurável (padrão: a cada hora).
6. **O painel** mostra os ganhos agregados, o detalhamento por serviço e a saúde dos contêineres.

## Configuração { #configuration }

### Variáveis de ambiente da UI { #ui-environment-variables }

| Variável | Padrão | Descrição |
|----------|--------|-----------|
| `TZ` | `UTC` | Fuso horário para agendamento e exibição |
| `CASHPILOT_SECRET_KEY` | *(gerada automaticamente)* | Chave de assinatura das sessões de login. Persistida em `/data/.secret_key`. **Não criptografa as credenciais** |
| `CASHPILOT_ENCRYPTION_KEY` | *(gerada automaticamente)* | Chave Fernet que criptografa as credenciais armazenadas em repouso. Persistida em `/data/.fernet_key`. Só é usada quando esse arquivo não existe, e nunca é gravada em `/data`. `CASHPILOT_ENCRYPTION_KEY_FILE` (um caminho) prevalece sobre as duas: veja [Chave de criptografia fora da pasta de dados](encryption-key.md) |
| `CASHPILOT_API_KEY` | *(em `/fleet`)* | Chave de registro compartilhada dos workers. Cada worker recebe a própria chave ao se registrar; veja [Frota](fleet.md) |
| `CASHPILOT_COLLECT_INTERVAL` | `60` | Minutos entre os ciclos de coleta de ganhos |
| `CASHPILOT_UI_PORT` | `8080` | Porta do host em que a UI é publicada. Defina-a no `.env` quando a 8080 estiver ocupada |
| `CASHPILOT_BIND_ADDR` | `127.0.0.1` | Interface do host em que a porta da UI é publicada. **Loopback por padrão**: o painel pode comandar o worker que tem acesso ao socket do Docker, então ele não fica exposto à sua rede logo de início. Defina um IP específico (por exemplo, um endereço do Tailscale/VPN) ou `0.0.0.0` para expô-lo, ou (preferível) coloque na frente um proxy reverso com autenticação |

A porta web da UI dentro do contêiner é fixa em `8080` (definida pelo `CMD` do contêiner). `CASHPILOT_UI_PORT` e `CASHPILOT_BIND_ADDR` escolhem apenas a porta e a interface do host em que ela é publicada.

### Variáveis de ambiente do worker { #worker-environment-variables }

| Variável | Padrão | Descrição |
|----------|--------|-----------|
| `TZ` | `UTC` | Fuso horário |
| `CASHPILOT_UI_URL` | -- | URL do contêiner da UI, por exemplo `http://cashpilot-ui:8080` |
| `CASHPILOT_API_KEY` | -- | Precisa ser igual à chave de registro da UI. Só é necessária para o registro; depois o worker usa a própria chave |
| `CASHPILOT_WORKER_NAME` | *(hostname)* | Nome de exibição deste worker no painel da frota |
| `CASHPILOT_WORKER_URL` | *(detectada automaticamente)* | URL que a UI usa para alcançar este worker, por exemplo `http://192.168.1.50:8081`. Defina-a explicitamente em frotas com vários hosts: a detecção automática pode informar um IP interno do contêiner que não é alcançável |
| `CASHPILOT_WORKER_BIND_ADDR` | `127.0.0.1` | **Compose de worker remoto (`docker-compose.worker.yml`)**: interface do host em que a porta da API do worker com acesso ao socket do Docker é publicada, loopback por padrão. O `docker-compose.yml` padrão não publica a porta 8081. A API do worker pode implantar/parar qualquer contêiner (= root no host), então, para um worker remoto, vincule uma interface privada/de VPN (por exemplo, um IP do Tailscale), **nunca** um IP público |
| `CASHPILOT_PORT` | `8081` | Porta que o worker **anuncia** à UI. Ela *não* muda a porta de escuta, que é fixada pelo `CMD` da imagem; veja a [referência de configuração](configuration.md) |

### Exemplo de Docker Compose { #docker-compose-example }

```yaml
--8<-- "docker-compose.yml"
```

!!! note "Este é o arquivo real"

    O bloco acima é incluído literalmente a partir do `docker-compose.yml` do
    repositório, então não tem como divergir do que realmente é distribuído. Antes, uma
    versão copiada à mão publicava a API do worker com acesso ao socket do Docker em todas as
    interfaces e fixava `:latest`, duas coisas que a página de
    [padrões de segurança](security-defaults.md) diz para você não fazer.

!!! warning "Acesso ao socket do Docker"
    O worker gerencia os contêineres dos serviços pelo Docker, mas não monta `/var/run/docker.sock`. O contêiner `cashpilot-socket-proxy` mantém o socket e repassa ao worker apenas as chamadas que ele faz, recusando contêineres privilegiados e binds de pastas do host que você não listou ([o que ele recusa](security-defaults.md#docker-socket-proxy)). A atualização pelo app é opcional: só roda com `CASHPILOT_COMPOSE_DIR=<this folder>` no `.env` ao lado do arquivo compose, e essa configuração deixa os contêineres fazerem bind da pasta, o que enfraquece o proxy ([o que isso custa](security-defaults.md#docker-socket-proxy)). Deixe-a sem definir e atualize com `docker compose pull && docker compose up -d`. O worker ainda controla todos os contêineres do host, então execute o CashPilot Club em uma máquina ou VLAN dedicada para ter a melhor segurança.

!!! tip "Persistência da chave secreta"
    As credenciais são criptografadas com `CASHPILOT_ENCRYPTION_KEY`, **não** com `CASHPILOT_SECRET_KEY`, que apenas assina as sessões de login. A chave de criptografia é gerada automaticamente na primeira execução e armazenada em `/data/.fernet_key`. **Faça backup desse arquivo.** Se o volume for recriado sem ele, uma chave nova é gerada e todas as credenciais armazenadas ficam ilegíveis para sempre. Definir `CASHPILOT_ENCRYPTION_KEY` serve para restaurar esse backup; o arquivo de chave sempre prevalece, então defini-la em uma instância saudável não muda nada.

!!! tip "Senhas e segredos na UI"
    Altere a sua própria senha a qualquer momento pelo menu do avatar -> **Change password** (Alterar senha) (disponível para todos os papéis); isso encerra as suas outras sessões. Em **Settings** (Configurações), os segredos armazenados são somente de escrita: digite um valor para alterá-lo ou deixe o campo em branco para manter o existente. As credenciais salvas nunca são enviadas de volta ao navegador.

## Atualizar o CashPilot Club { #updating-cashpilot }

O arquivo compose fixa uma série major.minor, como `drumsergio/cashpilot:X.Y`, então o `pull` baixa o patch mais recente dessa série:

```bash
docker compose pull
docker compose up -d
```

`docker compose pull` baixa a imagem publicada mais recente e `up -d` recria
apenas os contêineres cuja imagem mudou. Os arquivos compose distribuídos definem
`pull_policy: always`, então até um simples `docker compose up -d` baixa a
imagem mais recente primeiro.

**Pelo painel.** **Settings** (Configurações), **About and updates** (Sobre e atualizações) executa os mesmos dois
comandos para você a partir de um contêiner auxiliar de vida curta. O auxiliar lê os seus
arquivos compose e o `.env` ao lado deles (ou os arquivos que você passou com
`--env-file`), nunca o shell a partir do qual você iniciou o CashPilot Club. Suponha que você o iniciou com `CASHPILOT_UI_PORT=8088 docker compose up -d`.
A atualização colocaria o painel de volta na 8080, então ela para e explica o motivo
em vez disso. Coloque esse valor no `.env` e o botão funciona.

Cada servidor começa em **Announce only** (Só anunciar): o CashPilot Club mostra as novas versões dele e nunca o atualiza. Defina **Updates from CashPilot Club** (Atualizações pelo CashPilot Club) como **Allowed** (Permitidas) para esse servidor no mesmo cartão para ter o botão.

!!! note "Você **não** precisa recompilar"
    O CashPilot Club distribui imagens multi-arquitetura pré-compiladas no Docker Hub
    ([`drumsergio/cashpilot`](https://hub.docker.com/r/drumsergio/cashpilot),
    [`drumsergio/cashpilot-worker`](https://hub.docker.com/r/drumsergio/cashpilot-worker)).
    `docker compose build` / `--build` só importa se você compilar de propósito
    a partir do código-fonte com `docker-compose.build.yml`. Em instalações normais,
    `pull` + `up -d` é o procedimento de atualização completo e correto.

### Fixar uma versão específica { #pinning-a-specific-version }

Para ficar em uma versão exata, substitua a tag de série `X.Y` no
`docker-compose.yml` por uma tag de versão completa `X.Y.Z` em
`drumsergio/cashpilot` e em `drumsergio/cashpilot-worker` (sempre a mesma tag nos
dois) e remova `pull_policy: always`. Veja as tags no
[Docker Hub](https://hub.docker.com/r/drumsergio/cashpilot/tags).

Para passar a uma série mais nova, edite as duas tags: primeiro no host da UI, depois em
cada host de worker. Leia antes
[as etapas de cada versão no UPGRADING.md](upgrading.md). Até uma atualização
minor pode exigir mudanças no seu arquivo compose.

### Automatizar as atualizações (opcional) { #automating-updates-optional }

Se quiser atualizações sem intervenção, aponte um agendador para os mesmos dois comandos,
por exemplo com uma entrada diária no cron:

```cron
0 4 * * *  cd /path/to/cashpilot && docker compose pull && docker compose up -d
```

Ou rode um atualizador automático como o [Watchtower](https://containrrr.dev/watchtower/)
ou o [Diun](https://crazymax.dev/diun/) sobre os contêineres do CashPilot Club. Eles
são opcionais. O CashPilot Club não inclui um atualizador.

### Limpar imagens antigas { #cleaning-up-old-images }

O CashPilot Club apaga uma imagem somente depois que uma [atualização de imagem de app](image-updates.md)
a substituiu, e somente em um worker com acesso direto ao socket do Docker. Fora isso, cada
atualização e cada reimplantação pode deixar a imagem anterior no disco. Em uma frota de teste com três servidores, as imagens antigas
do CashPilot Club e dos apps de renda somaram cerca de 3 GB no total. Isso é pouco perto
do que outros programas no mesmo host costumam deixar para trás, então olhe o
host inteiro:

```bash
docker system df
```

O valor `RECLAIMABLE` na linha `Images` é o que o Docker poderia liberar.

**Por que o CashPilot Club não faz isso por você.** O worker alcança o Docker pelo
socket proxy. Para imagens, o proxy deixa que ele baixe uma e leia uma pelo nome,
e nada mais. Ele não consegue listar as imagens do host nem apagar nenhuma. Um worker que
conseguisse também veria e apagaria as imagens de todos os outros programas do host.
Veja [o que o proxy recusa](security-defaults.md#docker-socket-proxy).

**Passo 1: remova as imagens dangling.** Uma imagem dangling não tem tag. `docker image prune` mantém as imagens usadas por contêineres em execução ou parados. Uma atualização por uma tag móvel como `X.Y` ou `latest` pode deixar imagens dangling.

O comando remove imagens dangling em todo o host Docker, incluindo as de outras
aplicações. Confira a lista com `docker image ls --filter dangling=true` antes de remover as imagens.

```bash
docker image prune
```

Isso também apaga a imagem que você rodava antes de uma atualização sobre uma tag móvel: assim
que a nova imagem dessa série chega, a antiga fica sem tag. Para ter um caminho de volta, anote
a versão exata antes de atualizar (o rodapé da barra lateral a mostra), para
poder baixar `drumsergio/cashpilot:<X.Y.Z>` de novo. Ou fixe o arquivo compose em
uma tag exata `X.Y.Z`; aí a imagem antiga mantém a tag e o passo 2 se aplica.

No cron, `--force` pula a confirmação.

```cron
30 4 * * 0  docker image prune --force
```

!!! warning "Não adicione `-a`"
    `docker image prune -a` apaga todas as imagens que nenhum contêiner usa neste
    momento, dangling ou com tag. Isso inclui imagens de stacks que você parou de
    propósito e imagens que você compilou localmente e não consegue baixar de novo.

**Passo 2: remova as tags fixadas antigas.** Uma imagem fixada em uma versão mantém a tag
depois que você passa para uma mais nova, então o `prune` a ignora. Estas imagens do CashPilot Club são
fixadas:

| Repositório | O que a fixa |
|---|---|
| `drumsergio/cashpilot` | O arquivo compose (uma série antiga ou uma versão exata que você fixou) |
| `drumsergio/cashpilot-worker` | O arquivo compose, como acima |
| `drumsergio/cashpilot-tunnel` | O worker, uma tag por versão do worker |
| `drumsergio/cashpilot-earnapp` | A entrada do EarnApp no catálogo |
| `drumsergio/cashpilot-anyone` | A entrada do Anyone Protocol no catálogo |

O mesmo vale para a imagem de um serviço que você removeu: a tag dela permanece até você
removê-la. Uma imagem do catálogo fixada por digest, como a do MystNodes ou a do ProxyBase,
pode ficar dangling no armazenamento de imagens clássico e ser removida pelo passo 1. O
armazenamento de imagens do containerd pode manter a referência ao digest antigo depois que
você troca de digest. Localize-a com `docker image ls --digests`, verifique se nenhum contêiner a usa e remova essa referência exata com
`docker image rm repo@sha256:<old-digest>`.

Guarde a tag atual e a anterior para voltar de versão.
Liste as tags que você pode considerar remover. Um contêiner ainda pode usar a imagem pelo ID ou por outra tag. Este exemplo é para a imagem do worker.
Para outro repositório da tabela, mude `repo`:

```bash
repo=drumsergio/cashpilot-worker
used=$(docker ps -a --format '{{.Image}}')
docker image ls "$repo" --format '{{.Repository}}:{{.Tag}}' | grep -vxF "$used"
```

Verifique se algum contêiner usa a imagem imediatamente antes de remover cada tag antiga. O comando só remove a tag se o Docker não encontrar nenhum contêiner que use a imagem:

```bash
old_tag=X.Y.Z
image="$repo:$old_tag"
if containers=$(docker ps -aq --filter "ancestor=$image") && [ -z "$containers" ]; then
  docker image rm "$image"
fi
```

Deixe `-f` de fora
e preserve a imagem se o Docker indicar um conflito. O Docker pode remover uma tag
mesmo com um contêiner usando a imagem se restar outra referência. Se você recriar o contêiner com a tag removida, talvez precise baixar a imagem de novo.

A coluna **Host disk** (Disco do host) do painel mostra o espaço livre no sistema de arquivos que
contém o `/data` do worker. As imagens costumam ficar no mesmo sistema de arquivos, sob a
raiz de dados do Docker, mas nem sempre. `docker info --format '{{.DockerRootDir}}'`
mostra a raiz de dados do Docker. Com o armazenamento de imagens do containerd, o padrão em uma
instalação nova do Docker Engine 29, as imagens ficam sob a raiz do containerd,
normalmente `/var/lib/containerd`. `docker info --format '{{.Driver}}'` imprime
`overlayfs` para o armazenamento de imagens do containerd e `overlay2` para o clássico.
Verifique o espaço livre no sistema de arquivos que contém o diretório aplicável.

## Serviços compatíveis { #supported-services }

O CashPilot Club oferece suporte a **<!-- n:live -->66<!-- /n --> serviços** ativos ou em beta, em seis categorias:

- **Compartilhamento de largura de banda** (<!-- n:bandwidth -->18<!-- /n -->): compartilhe a sua largura de banda de internet para obter renda passiva
- **DePIN** (<!-- n:depin -->15<!-- /n -->): redes descentralizadas de infraestrutura física
- **Computação com GPU** (<!-- n:compute -->8<!-- /n -->): alugue a sua GPU para cargas de trabalho de IA e computação
- **Armazenamento** (<!-- n:storage -->3<!-- /n -->): compartilhe espaço em disco em redes de armazenamento descentralizadas
- **Mineração** (<!-- n:mining -->21<!-- /n -->): implante um minerador ou acompanhe um pool pelo endereço de pagamento ([Mineração](mining.md))
- **Sensores**: transmita dados de correção GNSS a partir de uma [estação onocoy](guides/onocoy.md)

Desses, **<!-- n:docker -->31<!-- /n -->** podem ser implantados e gerenciados automaticamente pelo Docker. O catálogo também acompanha <!-- n:tracked -->32<!-- /n --> serviços externos (<!-- n:extension -->18<!-- /n --> extensões de navegador, apps ou nós autogerenciados, <!-- n:gpu -->8<!-- /n --> nós de GPU, <!-- n:mining_pools -->6<!-- /n --> pools de mineração). O CashPilot Club lê os saldos deles onde existe um coletor. Outras <!-- n:manual_miners -->3<!-- /n --> entradas de mineração encaminham para guias de configuração externa e painéis dos provedores.

Veja o catálogo completo na seção [Guias de serviços](guides/index.md).

## Próximos passos { #next-steps }

- [Como funciona](how-it-works.md) -- Entenda o design que separa a UI e o worker
- [Gerenciamento da frota](fleet.md) -- Implante em vários servidores
- [Proteger a sua rede doméstica](home-network-security.md) -- Mantenha os contêineres fora da sua LAN, e quando o gVisor ajuda
- [Guias de serviços](guides/index.md) -- Instruções detalhadas de configuração para cada serviço
- [Remover o CashPilot Club por completo](uninstall.md) -- Remova tudo o que ele criou, para recomeçar ou para sair
