# Etapa 02 — Gerenciamento de memória

## Resumo executivo

O trabalho se concentrou em três custos demonstráveis: reservar um chunk de 4 MiB ao esgotar o primeiro chunk de uma lista, continuar crescendo o staging especulativo enquanto peças já devolvidas aguardam a quarentena e manter snapshots CPU ociosos durante escassez de commit. A implementação ajusta esses custos conforme o orçamento e registra falhas obrigatórias no estado da gravação. Os testes exercitam o alocador e a transferência de dados em D3D12. A estabilidade de uma sessão interativa e o efeito sobre FPS reais permanecem em aberto.

## Checkpoint 02A — Base e diagnóstico

Base local em 28/11/2026: `main` em `90bfc49`, com a mesma árvore Rust de `ae76423`. O diff entre os commits contém somente CI e roadmap. O stash `etapa-01-wip-preserved` e dois launchers RTX3050 não versionados já existiam. Não foi encontrado AGENTS.md no repositório.

| Armazenamento e dono | Criação, reúso e fim da vida | Pressão, fragmentação e sincronização |
|---|---|---|
| Upload de textura, `texture::Staging` | Footprints DX12, slice alinhado a 512 B de bloco mapeado de 64 MiB em `pool::staging` ou recurso committed. Cache e listas possuem Arc. A fila copy mantém Job e staging durante o trabalho. | Última referência devolve a peça a uma quarentena de 2.500 ms. Resting mede peças nessa fila. Só blocos integralmente livres podem sair. Buracos separados podem somar mais bytes que o maior pedido atendível. |
| Texturas placed e committed, `resource::HostTexture` | Pool por intervalos alinhados ou alocação própria conforme descrição. Private data COM devolve a peça ao destruir a textura. | Ripe considera submissões iniciadas e terminadas. O pool mantém blocos antecipados e usa mutex. Uma área livre parcial não libera o heap. |
| Texturas reservadas, `resource.rs` e `tiles.rs` | `use_texture_pool` exclui reservadas. Mapeamento de tiles em ordem com o upload. | Espaço virtual, estimativa de bytes poupados e uso DXGI medem coisas distintas. |
| Scratch e temporários de lista, `HostList` | Scratch subaloca em chunks, tenta o estoque de chunks por tamanho e depois cria upload. Pedidos grandes e outros uploads podem ser committed. Lista mantém referências até reset/reciclagem. | Mutex da lista e estoque separado. Alocações de 256 KiB e 4 MiB coincidem com os 974 erros de upload. Atribuição exclusiva ao scratch é provável, sem stack no log. |
| Readback, `list.rs`, `texback.rs`, `host/spans.rs` | Criação committed COPY_DEST. Lista retém buffers. Landing copia após execução. `texback` verifica ticket da alocação antes de escrever os texels. Queries têm outro ciclo de vida. | 34 erros no log. Readbacks podem conter dados necessários à CPU. Retorno antecipado generalizado após OOM comprometeria essas operações. |
| Mirrors e snapshots, `shadow.rs` | Shadow mantém cópia para coerência. Ranges pendentes protegem snapshot até landing. Ao acabar, pode ficar com o Shadow ou voltar ao estoque global de vetores. | Mutex por shadow e mutex do estoque. O estoque inativo mantém até 1.024 vetores por padrão, com teto de 512 MiB e exceção para o maior vetor. A pressão não alterava esse teto. Remover o snapshot ativo invalidaria o merge de escritas CPU/GPU. |
| Envios por submissão, `host/send.rs` | `Own` possui o buffer até a submissão terminar. Reúso best-fit, novos buffers arredondados para potência de dois com mínimo de 8 MiB. | Estoque separado, teto 768 MiB ou 256 MiB em BAR. Impacto real deste estoque no pico histórico pendente de medição. |
| Telemetria, `host.rs`, `host/panel.rs`, `residency.rs` | DXGI retorna budget e CurrentUsage local e non-local. Windows fornece RAM livre e margem de commit. O painel mede working set e private bytes separadamente. | A soma dos contadores lógicos inclui sobreposições. Amostras periódicas não atribuem bytes a um recurso específico. |

O log local `victory-nvidia-play-20261128-145919-13052.log` contém 714 avisos de upload de 256 KiB e 260 de 4 MiB. Os 34 de readback compreendem 24 de 256 KiB, cinco de 512 KiB, três de 32 KiB e dois de outros tamanhos. Confirmado: backoff do crescimento de blocos e admissão de prefetch já existem. Upload informa OOM à residência, readback originalmente apenas registrava o erro. Os 1.008 avisos representam chamadas ao driver, sem prova de um loop infinito. Pico de 1.791 MiB em resting e 373 MiB em ranges livres não demonstram memória imediatamente liberável. Vazamento e fração do pico atribuível a fences continuam pendentes de medição.

O pico de resting ocorreu às 12:01:17 de Brasília, em 36 blocos de staging, com 7 MiB mantidos por donos e 504 MiB livres. Aproximadamente cinco segundos depois havia 19 blocos e 983 MiB em resting. A rajada de OOM começou às 12:02:41. A sequência documenta criação e devolução rápidas. Não permite atribuir os erros, cerca de 84 segundos depois, à mesma memória. A hipótese de que bastava reduzir o prazo de 2.500 ms foi descartada para esta implementação. O relógio por si só não comprova conclusão de comandos em nenhuma fila.

## Checkpoint 02B — Staging e temporários

Em `pool.rs` o limite de blocos vazios de staging passa a ser publicado separadamente do limite para texturas. Antes, `room` podia reduzir o estoque a zero e a próxima alocação voltava a usar o limite da VRAM local. A tentativa de alocar pode usar um bloco recém-esvaziado. O sweep periódico continua podendo soltar até o último bloco livre.

O pool agora contabiliza em O(1) os bytes em quarentena. Em pressão alta ou crítica, com pelo menos um bloco de bytes em resting depois de processar devoluções vencidas, um pedido especulativo pode usar espaço livre, mas precisa aguardar para crescer. `texture.rs` distingue adiamento de um pedido inelegível para pooling. Só este último pode recorrer ao caminho committed. Pedidos de tabela e bakes mantêm acesso ao alocador. Essa política troca latência de prefetch por margem de memória. Com o mesmo backlog sustentado, o atraso na chegada de texturas pode ser perceptível.

Teste determinístico de 32 pedidos de meio bloco devolvidos imediatamente, iniciado em pool vazio: o pico de resting passa de 1.024 para 64 MiB e o número de blocos criados passa de 16 para 1. Os 30 pedidos adiados completam em lotes de dois depois do vencimento da quarentena. O último lote entra em 37,5 s de **relógio simulado**. Esse custo impede interpretar a redução de 93,75% como ganho gratuito ou extrapolá-la para gameplay. Os testes de fragmentação, coalescência, alinhamento, reúso, backlog e falha de crescimento passaram. Próxima medição: tempo até a fila de texturas esvaziar em uma cena equivalente.

## Checkpoint 02C — Orçamentos

A política de `residency.rs` reaproveita a consulta DXGI e a amostra de memória do sweep periódico. Não há consulta ao Windows por pedido de scratch. O valor usado é o orçamento de cada segmento. Budget zero não ativa os critérios percentuais. As margens de saída abaixo são hipóteses de engenharia para calibração.

| Estado | Entrada e histerese | Efeito experimental |
|---|---|---|
| Normal (0) | Todos os critérios liberados | Granularidade anterior de scratch e estoque anterior de snapshots |
| Moderada (1) | RAM ≤ 3 GiB ou commit ≤ 4 GiB, saída em 5/6 GiB. Local ≥ 90%, saída abaixo de 80%. Non-local ≥ 80%, saída abaixo de 70%. | Até 256 MiB de snapshots inativos |
| Alta (2) | Mínimo de RAM e commit ≤ 2 GiB, saída em 3 GiB. Non-local ≥ 95%, saída abaixo de 85%. | Até 64 MiB de snapshots. Scratch novo dimensionado em potências de dois, de 256 KiB a 4 MiB para os pedidos subalocáveis. Admissão de staging especulativo conforme backlog. |
| Crítica (3) | Mínimo de RAM e commit ≤ 1 GiB, saída em 1,5 GiB | Estoque de snapshots sem capacidade ociosa, demais restrições de alta. O backoff de OOM e a reserva de commit preexistentes continuam independentes. |

O estado mais grave tem precedência. O teste reduz e restaura o budget durante a execução e atravessa as bandas de histerese. Caches e recursos em uso conservam seus donos. Próxima medição: frequência de mudança de estado e custo de recriação sob carga oscilante.

## Checkpoint 02D — Falhas de alocação

Upload e readback preservam o HRESULT da tentativa. Cada falha real é reportada. Após E_OUTOFMEMORY, a recuperação tenta retirar o estoque de snapshots ociosos com `try_lock`, solta o mutex e destrói os vetores. Só há uma segunda tentativa se havia capacidade de fato devolvida ao alocador CPU. A devolução não garante que o Windows vá conceder a próxima alocação. Outros HRESULTs seguem sem retry.

Falha persistente em readback obrigatório, scratch de descritor constante ou upload de plano invalida a gravação em questão. Solicitações obrigatórias seguintes nessa gravação encontram o erro antes de entrar no driver. `Close` síncrono devolve o primeiro HRESULT, inclusive se a falha ocorreu em uma parte anterior. `Reset` abre uma nova gravação. Se uma lista incompleta chega à submissão, inclusive via tradução assíncrona, o caminho fatal existente encerra a execução com diagnóstico antes de executar aquela gravação. Isso muda o comportamento visível de consumidores que ignoram erros. Listas independentes ainda podem alocar e falhar. Não há serialização global de tentativas, sleep em locks nem espera da GPU para recuperar memória.

Os testes injetam falha recuperável, falta de memória sem estoque ocioso, segunda falha e HRESULT diferente de OOM. A carga concorrente usa oito listas e 126 pedidos obrigatórios por lista. Em modo adaptativo, a função de alocação injetada é chamada oito vezes de 1.008 pedidos, e o próximo pedido após cada Reset volta a ser atendido. A unidade de contenção é a gravação. Essa distribuição sintética não identifica quantas listas originaram os 1.008 eventos históricos. Próxima medição: distinguir o número de gravações afetadas e pedidos por categoria durante uma rajada real.

## Checkpoint 02E — Snapshots, mirrors e locks

`shadow.rs` limita o estoque de vetores que voltaram depois do último range pendente. O sweep tenta reduzir também um estoque que parou de receber devoluções. Em pressão normal permanece a exceção anterior do maior vetor. Em pressão superior um vetor excessivo deixa espaço para menores. A reserva de um vetor novo e a destruição de vetores retirados ocorrem fora do mutex do estoque. O teste executa 10.000 devoluções com oito entradas permitidas e verifica os dados de um vetor ainda em uso através do trim.

Mirrors, snapshots ativos para merge e cópias da GPU têm contratos diferentes. Foi descartada a eliminação geral da cópia CPU porque `Shadow::writing` e o landing comparam dados sujeitos a escrita concorrente. O cache de snapshots ainda associados aos Shadows tem orçamento distinto, padrão de 256 MiB. O caminho de planos de vídeo pode possuir tanto staging quanto um upload por lista. O primeiro também carrega metadados e estado do conteúdo. A separação dessas funções permanece pendente de medição. Não se alterou o working set por API nem a configuração de paginação.

## Arquivos e invariantes de sincronização

- `host.rs` e `residency.rs` implementam amostragem, scratch, recuperação, erro de gravação e ensaios D3D12. `pool.rs` e `texture.rs` aplicam os limites e preservam a distinção entre adiamento e fallback.
- `shadow.rs` gerencia os snapshots livres. `list.rs`, `texback.rs` e `draw.rs` encaminham falhas obrigatórias. `texture/ahead.rs` mantém a preparação especulativa. `host/memory_tests.rs` contém testes de transferência, integridade e falha de alocação. `docs/ROADMAP.md` registra o estágio real.
- O último dono devolve a peça do staging. A quarentena e os sinais de conclusão continuam independentes. Um bloco só é retirado com um intervalo livre que cobre o bloco inteiro. Uma lista mantém suas referências até reset/reciclagem conforme a disciplina existente. Repetir uma tentativa de upload cria um novo objeto após a destruição dos locais da tentativa anterior.
- O teste com fence controlada segura uma fila direct, enfileira duas cópias, observa o sinal de conclusão pendente, libera a fila e compara todos os 320 KiB após o sinal final. Os blocos unsafe desse ensaio e do benchmark documentam posse, extensão e validade dos recursos. A chamada de Close acessa a lista do título com a mesma invariante de vida do lookup existente.
- Os testes da Etapa 01 continuam cobrindo bypass das reservadas, tiling D3D12, recorte de fingerprint a partir do mip visto, limpeza de `checked` e classificação dos bytes nos pools.

## Validação e comparação A/B

- A suíte serial do workspace passou. GPU em série: 465 aprovados e 37 ignorados. Com `diagnostics`: 518 aprovados e 37 ignorados. As baselines em série somaram 457 e 510 aprovados, respectivamente.
- Política de assets: 301 arquivos aprovados. Compilação release de `victory` concluída em `target/release/victory.exe`.
- Clippy do workspace com todos os alvos e features concluiu no modo de avisos. A variante com `-D warnings` falha em lints preexistentes, verificados contra `90bfc49`: `manual_is_multiple_of` em `descriptor.rs` e `shadow.rs`, `let_and_return` em um teste de shader e `some_filter` em `gameinput.rs`.

Na RTX 3050 Laptop de 6 GB (driver NVIDIA 621.40), executei três pares de processos novos depois de concluir a suíte, invertendo a ordem de `VICTORY_ADAPTIVE_MEMORY=0` e `1` no segundo par, com `VICTORY_ADAPTER=RTX`. Cada processo executou 36 rodadas do teste abaixo, com pressão alta injetada somente no caminho adaptativo. Cada rodada usa 32 listas para copiar 10 MiB e aguarda uma fence. O teste verificou byte a byte a saída da última rodada de cada processo. As rodadas 0–5 ficam fora dos percentis de regime, calculados pelo posto mais próximo sobre 90 amostras de cada configuração. Os picos e mínimos incluem o aquecimento. As temperaturas medidas imediatamente antes e depois dos processos ficaram entre 41,03 e 42,91 °C.

```powershell
cargo test --offline -p victory-gpu --lib scratch_allocation_comparison -- --ignored --nocapture --test-threads=1
```

| Métrica | Regra anterior | Adaptativa |
|---|---:|---:|
| Scratch mantido pelas listas por rodada | 136 MiB | 16 MiB |
| Novas alocações na primeira rodada / por rodada em regime | 64 / 2 | 64 / 0 |
| Pico de private bytes | 301,8 MiB | 181,7 MiB |
| Pico de working set | 275,1 MiB | 154,9 MiB |
| Mínimo de RAM física livre | 6.538 MiB | 6.646 MiB |
| Mínimo de commit disponível | 17.435 MiB | 17.525 MiB |
| Uso DXGI local / compartilhado | 11,4 / 179,2 MiB | 11,4 / 59,2 MiB |
| Tempo de rodada P50 / P95 / P99 | 6,30 / 8,35 / 13,46 ms | 5,36 / 8,33 / 19,92 ms |
| Submissão P50 / P95 / P99 | 64 / 135 / 286 µs | 78 / 133 / 208 µs |
| Espera de fence P50 / P95 / P99 | 2,31 / 2,73 / 3,30 ms | 2,32 / 2,97 / 4,34 ms |

O scratch caiu 88,2%, o pico de private bytes caiu 39,8% e o uso DXGI compartilhado caiu 120 MiB nesta carga. O P99 aumentou tanto na rodada inteira quanto na espera de fence. A rodada anterior de A/B, executada em paralelo com a suíte, reproduziu os ganhos de memória e mostrou P99 da rodada inteira no sentido oposto. A variação de cauda continua aberta. Os tempos medem cópias sintéticas com pressão injetada, sem renderização de uma cena. Os logs locais das seis execuções finais estão em `target/etapa02-final-ab-*.log`.

## Reversão e continuidade

Definir `VICTORY_ADAPTIVE_MEMORY=0` **no processo antes da inicialização** seleciona a política anterior de scratch, snapshots, crescimento de staging e tratamento de OOM. Reiniciar sem essa variável reativa a política. Para reverter o fonte, revisar o diff local dos módulos acima e do roadmap contra `90bfc49` e retirar somente os hunks da etapa. O relatório pode ser conservado como checkpoint.

Faltam A/B com renderização representativa, longa duração, verificação visual das texturas adiadas e outra configuração de RAM/VRAM. Em cada cena autorizada, usar o mesmo checkpoint e resolução, alternar a opção em processos novos, separar carregamento, aquecimento e regime, registrar o driver e temperaturas e confrontar P50/P95/P99, espera de fence, uso DXGI e memória do processo. A fila estimada a 95% no log histórico não é uma medição da utilização física da GPU.
