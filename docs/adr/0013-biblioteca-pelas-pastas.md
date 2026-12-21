# 0013 A biblioteca lê as pastas

Data: 2026-12-21
Status: aceita; substitui o "catálogo com banco" previsto na ADR 0007

## Contexto

A v0.2 traz a biblioteca: ver as fotos em grade, dar estrelas, escolher e rejeitar, pôr etiquetas de cor. Os editores de fotos fazem isso de dois jeitos: lendo as pastas como estão, ou importando as fotos para um catálogo central, que vira a fonte da verdade.

## Decisão

- A biblioteca mostra as pastas como estão no disco, sem importar nem copiar nada. De início, a pasta Imagens do sistema com as subpastas; a pessoa acrescenta e tira outras. Tirar uma pasta da lista não apaga nada.
- Estrelas, Escolhida/Rejeitada e a etiqueta de cor ficam no arquivo de ajustes da foto (ADR 0007 e 0012), junto dos Ajustes, num só registro lido e gravado por um só caminho.
- Miniaturas e um índice ficam num cache (`~/.cache/revela`), que o Revela refaz a partir das pastas se for apagado.
- A pasta é vigiada: foto nova aparece sozinha. Pasta de um disco desligado continua na lista, marcada como desconectada.

## Alternativas

| Alternativa | Por que não |
|---|---|
| Catálogo que importa (banco central) | O banco vira a fonte da verdade: foto movida ou renomeada fora do Revela some até ser reencontrada, e as marcas não acompanham a pasta. |
| Marcas num banco, ajustes no arquivo | Duas fontes da verdade para a mesma foto; um backup da pasta levaria só metade. |

## Consequências

Mover ou renomear no gerenciador de arquivos continua valendo. Coleções virtuais (fotos de pastas diferentes num só grupo) ficam de fora até haver um pedido. Abrir uma pasta enorme pela primeira vez lê os metadados de cada foto; as vezes seguintes usam o índice.
