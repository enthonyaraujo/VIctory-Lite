# Etapa 09 — Caminho crítico CPU/GPU

## Decisão e baseline

O ensaio compara a regravação dos draws pelo tradutor com a execução de um bundle D3D12 imutável. O protótipo vive no teste release. A base é a main em `e1c3c86e821938d9ae1f9fa4b3be7cbe9c70a85a` com as Etapas 07 e 08 locais. O CLI da Etapa 08 preservado tem SHA-256 `A1C3F3DEE0FDF3AC2AD881BEDFBB311F86C86FC353C97BCD13208A3B4CF3F863`. O runner usa o libtest preservado para repetir a cena antiga.

## Evidência interativa

A análise percorreu as 234.575 linhas dos dez logs disponíveis. O extrator em `scripts/analyze-stage09.py` produz contagens por sessão, hashes, extremos e medianas em `target/stage09-results/logs.json`. As amostras THIN, de preparação e de fila são pareadas pelo timestamp mais próximo dentro de meio segundo. As sessões principais têm o mesmo identificador de executável. O cabeçalho de BALANCED registra residência ligada e escalonamento auto. A telemetria confirma quatro workers nesse caso e oito no convencional.

| Indicador | CONVENTIONAL, PID 11456 | BALANCED, PID 12308 |
|---|---:|---:|
| Linhas | 58.799 | 22.713 |
| Janelas com ≥1.000 draws | 180 | 29 |
| Draws/frame medianos nessas janelas | 4.389 | 2.341 |
| FPS médio / mediano | 9,90 / 10,25 | 12,40 / 11,70 |
| Frame mediano das janelas | 97,3 ms | 85,8 ms |
| Janelas com ≥4.000 draws / FPS médio | 123 / 8,99 | 2 / 9,20 |
| Preparação ativa / refresh mediano | 38,75 / 11,55 ms | 30,40 / 8,70 ms |
| Cópias na preparação / cópia de volta | 12,2 / 15,15 ms | 9,0 / 13,0 ms |
| THIN acumulado / fila ocupada | 362,35 ms / 93% | 224,60 ms / 96% |
| Fila vazia / enquanto submit trabalhava | 6,55 / 5,05 ms | 3,20 / 3,10 ms |
| Maior frame da sessão | 3.880 ms | 3.812 ms |
| Mínimos de RAM / commit livres | 35 / 291 MiB | 499 / 739 MiB |
| Máximos privados / DXGI não local | 19.918 / 7.415 MiB | 18.276 / 6.205 MiB |
| Pico de staging em quarentena / backing | 1.220 / 1.344 MiB | 1.427 / 1.472 MiB |

As duas janelas pesadas de BALANCED têm preparação mediana de 43,6 ms e frame de 108,95 ms. A diferença na composição das sessões impede atribuir ao perfil os 2,50 FPS de diferença na média geral.

## Ordem de execução e gargalos

1. As chamadas do produtor chegam em `list.rs`. Os workers de `list/thin.rs` traduzem listas distintas simultaneamente. `draw.rs` resolve bindings, PSOs e descritores para o estado daquele draw. A ordem dentro de cada lista precede sua publicação. O tempo THIN é a soma entre workers.
2. A fila lógica de `queue.rs` entrega listas destacadas, waits, signals e presents a `queue/behind.rs`. A lane preserva dependências e ordem dentro de cada fila. A espera por tradução e o planejamento da submissão podem coincidir com a execução do frame anterior.
3. No host, a submissão identifica writes, compara os mirrors, prepara refreshes, cópias, snapshots e preludes. O write watch e as escritas GPU pendentes delimitam o ponto em que uma versão pode ser consumida. `refresh_front` já antecipa intervalos dentro da submissão e usa workers. Barreiras e dependências entre listas definem o trecho serial.
4. A fila direta executa passes gráficos, dispatches e cópias. O backend pode usar a fila compute quando os recursos e a lista o permitem. A fila copy atende transferências elegíveis. Uma fence ordena a passagem de um recurso entre produtores e consumidores. O readback aguarda o último escritor antes de publicar bytes para a CPU.
5. A apresentação usa os planos do host e, quando configurado, o upscaler. Os workers de conclusão sinalizam os resultados e a aposentadoria libera referências elegíveis depois do watermark e das fences. A fila de recursos aposentados pode conter várias referências ao mesmo backing.

| Prioridade | Observação e consequência |
|---|---|
| 1. Preparação e publicação de resultados | Os 30,4 ms de preparação já consomem 91% do orçamento de 33,33 ms em BALANCED. A cópia de volta custa outros 13 ms na janela mediana. Só uma correlação por frame pode dizer qual parte retarda a próxima apresentação. |
| 2. Trabalho entregue à GPU | A fila raramente esvazia. BALANCED registra medianas de 139 passes de hash e 298 passes de comparação por frame 3D. Sem timestamps desses passes na sessão histórica, 96% de fila ocupada não quantifica custo de shader, cópia ou paginação. |
| 3. Tradução paralela | Mesmo com quatro workers há 224,6 ms agregados por frame. Reutilizar comandos imutáveis é uma hipótese testável. A concorrência e a fila pronta impedem converter essa soma em economia de tempo de parede. |
| 4. Pressão de memória e cauda | As duas sessões caem abaixo dos limites de RAM e commit previstos para ensaios. Podem ocorrer stalls de residência, driver e SO. Os logs não incluem contagem de page-ins por frame. |
| 5. Locks | No pior intervalo de 5 s, o lock de submit acumulou 922,38 ms no convencional e 252,87 ms no BALANCED. O lock da lane chegou a 27,58 e 2,24 ms. Esses máximos não identificam o frame mais lento. |

Os eventos de CPU usam o relógio monotônico de Windows por meio de Instant. Queries D3D12 na cena medem trabalho da fila. O caminho diagnóstico existente `VICTORY_GPU_TIMING` divide submissões síncronas e pode alterar a sobreposição. WPR está instalado, mas as sessões históricas contêm logs textuais. Atribuir falhas de página ou ocupação de unidades de shader a elas exigiria uma captura contemporânea.

## Alternativas, lifetime e limites de memória

O cache proposto para comandos arbitrários exigiria versionar o conteúdo da lista, PSOs, root signatures, heaps de descritores, endereços GPU e aliases. Um endereço reutilizado após aposentadoria não identifica a mesma geração. No ensaio, cada geração imutável possui sua própria OnceLock, PSO, allocator e bundle. Os workers podem publicar uma única gravação. Cada bundle fixa a topologia e o PSO usados na gravação. RTV, viewport e scissor vêm da lista direta do frame. A troca do shader branco pelo preto força a segunda geração e a imagem inteira é conferida. C regrava os 512 draws em cada lista. D executa exatamente os mesmos comandos no bundle. Critérios de adoção incluem ≥20% no caminho crítico, cauda melhor nas duas ordens, integridade e memória estável. [Semântica D3D12 de bundles](https://learn.microsoft.com/en-us/windows/win32/direct3d12/recording-command-lists-and-bundles).

A preparação antecipada de bytes pelo submit enfrenta uma limitação diferente. Na janela BALANCED mediana, de 6.108 refreshes, 5.554 já eram conhecidos como limpos. Antecipar cópias de todos aumentaria RAM e largura de banda. Uma extensão segura precisa identificar o mirror, a geração de escrita e o intervalo, limitar o trabalho pendente e validar a geração depois das dependências na submissão. Não há medição de taxa de acerto dessas versões entre gravação e consumo. O caminho atual continua responsável por consultar writes e processar invalidações.

No staging, a textura produz a fatia e cada lista pode prolongar sua vida. `texture::Staging::drop` só devolve a fatia imediatamente se a última referência acabou, a cópia dedicada foi confirmada e o marcador mantém uso exclusivo pela copy queue. Uso por gráficos invalida essa prova. Outros drops seguem para a quarentena de 2,5 s em `pool.rs`. O máximo de uma janela BALANCED foi 2.629 reciclagens confirmadas e 181.754.880 bytes. O contador mede fluxo, enquanto 1.427 MiB mede estoque. Faltam contadores por motivo de entrada para repartir o pico entre fatias com uso gráfico e outros lifetimes. Reduzir o intervalo geral arriscaria sobrescrever upload em uso. Os perfis antigos já limitam o especulativo por orçamento, liberam blocos vazios e retiram referências progressivamente. Working set, private bytes, staging, snapshots, mirrors e DXGI têm sobreposição.

## Ensaio de bancada

A baseline A–B–B–A usa o executável de testes original da Etapa 08, 2.048 draws e uma fila direta. A comparação C–D–D–C usa 4.096 draws, oito listas THIN, dispatches, streaming de 1 a 8 fatias de 128 KiB, mudança de RTV por back buffer e duas gerações de pipeline. Um buffer recebe bytes diferentes a cada frame na fila direta, a compute atualiza uma palavra e a copy devolve tudo por readback. Fences crescentes ordenam as três filas. Os 131.072 bytes do buffer e os 32.768 pixels da imagem são conferidos a cada frame. O teste usa 12 apresentações de aquecimento e 100 medidas. O percentil 99 tem resolução de um frame e 1% low é o inverso do maior intervalo. A carga tem mais draws que a anterior, mas sua área de rasterização e seu conjunto de recursos continuam pequenos.

`scripts/bench-stage09.py` verifica tomada, repouso da GPU, RAM e commit antes de cada passagem. O monitor acompanha o orçamento DXGI não local e encerra em OOM, device removal, pressão crítica ou dez segundos sem progresso. As passagens usam texturas próprias, Frame Generation desligada e a mesma apresentação em 256 × 128. Os braços E–F–F–E repetem a carga de 4.096 com o backend preservado, convencional e BALANCED respectivamente, para fornecer controles com a mesma complexidade. FPS mede apresentações S_OK por segundo de parede no fixture.

## Resultados por passagem

As colunas de tempo estão em microssegundos. Privada e não local são picos por processo em MiB. Cada linha reúne 100 frames medidos. O JSON local inclui temperatura inicial, clock, mínimos de RAM/commit, contadores e medições de GPU por fila.

| Braço | FPS médio | FPS mediano¹ | 1% low | Frame P50/P95/P99 | Prep P50 | Maior frame | Privada / não local |
|---|---:|---:|---:|---|---:|---:|---|
| A-0 | 624.69 | 763.9 | 35.83 | 1309 / 1694 / 1898 | 357 | 27910 | 334 / 164 |
| B-1 | 786.74 | 760.5 | 556.17 | 1315 / 1624 / 1762 | 333 | 1798 | 215 / 101 |
| B-2 | 551.44 | 574.7 | 319.69 | 1740 / 2419 / 2812 | 507 | 3128 | 210 / 100 |
| A-3 | 559.11 | 801.9 | 17.85 | 1247 / 1509 / 2034 | 324 | 56022 | 281 / 164 |
| E-0 | 528.23 | 672.9 | 50.66 | 1486 / 3078 / 8435 | 331 | 19740 | 372 / 190 |
| F-1 | 733.15 | 760.5 | 392.00 | 1315 / 1994 / 2102 | 300 | 2551 | 244 / 122 |
| F-2 | 777.90 | 768.6 | 390.02 | 1301 / 1743 / 1903 | 294 | 2564 | 244 / 122 |
| E-3 | 750.04 | 788.6 | 155.84 | 1268 / 1780 / 2078 | 279 | 6417 | 334 / 192 |
| C-0 | 686.74 | 713.8 | 379.08 | 1401 / 1980 / 2262 | 347 | 2638 | 246 / 122 |
| D-1 | 831.55 | 827.1 | 395.41 | 1209 / 1497 / 2274 | 265 | 2529 | 247 / 123 |
| D-2 | 611.98 | 673.4 | 290.28 | 1485 / 2666 / 2867 | 358 | 3445 | 245 / 123 |
| C-3 | 712.84 | 758.7 | 363.24 | 1318 / 2064 / 2218 | 319 | 2753 | 246 / 122 |

¹ FPS mediano calculado a partir do P50 do intervalo. O maior frame de A/B foi reconstruído do 1% low arredondado.

| Braço | Upload / renderização / readback na direta, médias (µs) | Compute / copy dedicadas, médias (µs) | Espera CPU pela última fence P50/P95/P99 (µs) |
|---|---|---|---|
| E-0 | 121.2 / 122.7 / 22.6 | 1.8 / 6.9 | 74.0 / 327.0 / 586.0 |
| F-1 | 117.2 / 122.5 / 22.6 | 1.7 / 6.5 | 75.0 / 129.0 / 369.0 |
| F-2 | 113.4 / 122.2 / 23.2 | 1.7 / 6.1 | 75.0 / 123.0 / 137.0 |
| E-3 | 114.7 / 122.2 / 23.1 | 1.7 / 6.8 | 77.0 / 117.0 / 131.0 |
| C-0 | 115.0 / 122.1 / 22.3 | 1.7 / 6.4 | 75.0 / 115.0 / 457.0 |
| D-1 | 112.7 / 123.3 / 22.9 | 1.7 / 7.1 | 78.0 / 121.0 / 135.0 |
| D-2 | 114.8 / 124.0 / 21.8 | 1.7 / 6.2 | 75.0 / 119.0 / 175.0 |
| C-3 | 124.5 / 122.2 / 22.7 | 1.7 / 6.6 | 74.0 / 133.0 / 442.0 |

No pico de quarentena do BALANCED (10:59:26 UTC), o staging tinha 23 blocos, 44 MiB ocupados e zero MiB livres para alocar imediatamente. No mesmo instante, o pool de texturas tinha 1.422 MiB ocupados e 127 MiB livres distribuídos em 667 intervalos. Os mirrors chegaram a 848 MiB em ambas as sessões. A capacidade ociosa máxima de snapshots atingiu 126,2/90,4 MiB e a de scratch 123,8/122,5 MiB, respectivamente. O P99 de espera da fence de mapped atingiu os limites de bucket de 8.191/4.095 µs no pior intervalo. Esses contadores localizam consumidores e esperas, mas não individualizam páginas do SO nem estabelecem a causa de cada engasgo.

## Resultado da intervenção

Na ida C–D, a preparação mediana caiu de 347 para 265 µs (−23,6%). Na volta, D ficou em 358 µs contra 319 µs em C (+12,2%). O tempo de GPU do trecho de renderização permaneceu entre 122 e 124 µs e o pico de memória não local passou de 122 para 123 MiB. O frame P99 aumentou 12 µs na ida e 649 µs na volta. A exigência de ganho repetido não foi atingida. O bundle permanece restrito ao teste e a execução convencional continua disponível para qualquer conteúdo.

Os timestamps na fila direta separam upload com transições, listas mistas de draws/dispatches e readback com transições. A compute e a copy dedicadas têm queries próprias, com frequência de cada fila. A coluna de espera é o tempo de parede da CPU ao aguardar a última fence. Ela inclui escalonamento do Windows. Nenhuma dessas durações deve ser adicionada ao intervalo entre apresentações. Os testes verificaram 3.670.016 pixels por passagem de 112 frames e, na carga ampliada, mais 14 MiB de dados por passagem após as dependências entre filas. O verificador testa a saída e a troca de geração. Muitos draws cobrem os mesmos pixels e a imagem sozinha não conta primitives. O código emite todos os draws em ambos os braços.

## Streamline e retenção

Comparamos quatro processos release em ordem apresentação normal–proxy–proxy–normal. Cada um executou 120 avaliações de DLSS Quality sobre os mesmos recursos autorais e apresentou após cada avaliação, sem geração de frames. A sonda do CLI agora respeita `VICTORY_FRAMEGEN=0` também na verificação sem proxy e registra o uso local/não local do adaptador após 1, 30, 60, 90 e 120 avaliações.

| Apresentação | Avisos presentCommon por passagem | Pico privado (MiB) | Pico DXGI não local (MiB) |
|---|---|---|---|
| Normal | 1 / 1 | 438 / 443 | 41 / 43 |
| Proxy Streamline | 0 / 0 | 439 / 441 | 40 / 40 |

O aviso dependeu da rota de apresentação neste ensaio. Dentro de cada processo, o uso DXGI ficou idêntico nas amostras de 30 a 120 frames nos dois modos. As quatro sessões encerraram o SDK com sucesso. A carga reutiliza os recursos e não reproduz o crescimento de vários GiB da sessão interativa. O número de objetos internos coletados pelo SDK permanece desconhecido. O primeiro piloto com o binário antigo atingiu dez segundos sem confirmação de progresso e foi encerrado. A repetição do piloto completou 120 avaliações. A matriz usa marcadores de avaliações concluídas para medir progresso e conserva o prazo de dez segundos.

## Escopo, reprodução e viabilidade

As alterações da etapa estão em `crates/victory-gpu/src/host/stage08_tests.rs` (fixture compartilhado, três filas, timestamps, bundles e integridade), `crates/victory-gpu/src/streamline.rs` (sonda do subcomando de diagnóstico), `scripts/analyze-stage09.py`, `scripts/bench-stage09.py`, no monitor compartilhado `scripts/bench-stage07.py`, neste relatório e no roadmap. A matriz numérica local fica em `target/stage09-results/comparativos.json`. O diretório contém também a baseline, saídas por braço e resultados dos comandos Cargo. Os logs interativos originais permanecem no diretório local do usuário.

Para reproduzir no Windows, preservar o CLI e o libtest release da Etapa 08 antes de compilar. Na raiz do checkout, executar `cargo test --release -p victory-gpu --lib --no-run` para obter o caminho do libtest novo. Executar o runner com cada binário e o caso correspondente.

```powershell
python scripts/analyze-stage09.py "$env:LOCALAPPDATA/victory/logs"
python scripts/bench-stage09.py target/stage09-results/etapa08-tests.exe baseline
python scripts/bench-stage09.py $fixture profiles
python scripts/bench-stage09.py $fixture scene
python scripts/bench-stage09.py target/release/victory.exe streamline
```

No exemplo, `$fixture` é o caminho do executável mostrado pelo Cargo após a compilação. O runner requer nvidia-smi para confirmar repouso neste notebook. A temperatura e o clock são amostrados antes das passagens. A carga alternada reduz efeitos de ordem, mas a temperatura da CPU não foi controlada. A baseline antiga também coincidiu em parte com compilação e só serve de referência para a carga antiga. C/D exercitam o mesmo trabalho e foram medidos depois da compilação. As medições não abrangem sessões prolongadas ou todos os padrões de aliasing do runtime.

No hardware de referência, passar do frame mediano de 85,8 para 33,33 ms exigiria retirar cerca de 52,5 ms do caminho crítico. Mesmo eliminar os 8,7 ms de refresh mediano seria insuficiente, e boa parte do refresh já é paralela ou protegida por dependências. Nos cenários com 4.000 draws ou mais, a estimativa BALANCED repousa em apenas duas janelas. Os dados não sustentam uma previsão de 30 FPS. O diagnóstico aponta para medir a dependência do próximo submit em relação ao readback anterior e aos passes de comparação, antes de investir em cache geral de comandos.

## Validação de integridade e artefatos

A suíte GPU convencional executou 527 testes e a variante diagnostics executou 580. Ambas terminaram com zero falhas e 51 casos ignorados na suíte padrão. Os dois casos novos marcados para execução sob o monitor foram executados explicitamente em release. Eles exercitam gravação concorrente, reutilização depois da fence, acesso a três filas em ordem e invalidação pelo ciclo de vida de uma geração de shader. Os testes antigos de submissão concorrente com fence atrasada, rejeição de device removal, quarentena e ordenação entre filas também passaram.

No A/B final de 4.096 draws, a temperatura inicial variou entre 43,62 e 43,97 °C e o clock gráfico inicial foi 1.432 MHz. O menor valor amostrado de RAM livre foi 6.764 MiB e o de commit disponível foi 14.592 MiB em C/D. Tanto o stream fixo quanto as rajadas de upload ficaram dentro das proteções. A bancada não simula o volume de paginação do jogo.

Executável de entrega em `target/release/victory.exe`, SHA-256 `366295EEC3FC8A59AF3D9D8F771FAEA2902DBD1F7EEF9B4F08BB821B3701653D`. A matriz de apresentação usou o build imediatamente anterior à correção textual da mensagem de Frame Generation no modo sem proxy. O executável de entrega voltou a completar as 120 apresentações com o proxy e encerrou o SDK com código zero.

| Validação final | Resultado |
|---|---|
| `cargo check --workspace` | Passou |
| `cargo test -p victory-gpu --lib -- --test-threads=1` | 527 passaram, 51 ignorados |
| `cargo test -p victory-gpu --lib --features diagnostics -- --test-threads=1` | 580 passaram, 51 ignorados |
| `cargo test --workspace -- --test-threads=1` | 1.200 passaram, 64 ignorados, zero falhas |
| `cargo clippy -p victory-gpu --all-targets` | Passou |
| `cargo xtask policy` | 325 arquivos aprovados |
| `cargo build --release -p victory` | Passou |
| `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` | Passou |

Na primeira execução dentro do sandbox, o teste de rede local `only_loopback_is_reachable` falhou e o compilador recorreu a cópias no cache incremental após falhas de hard link. Na repetição com acesso ao loopback local, a suíte completa passou. O linker MSVC emitiu avisos de criação de .lib/.exp no workspace e no build release. Os totais acima excluem relatórios de subprocessos filtrados para evitar dupla contagem.
