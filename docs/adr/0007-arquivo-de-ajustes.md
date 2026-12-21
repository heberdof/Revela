# 0007 Os Ajustes num arquivo ao lado da foto

Data: 2026-12-20
Status: aceita (Q15); o lugar do arquivo mudou na ADR 0012

## Contexto

O original nunca muda. Os Ajustes precisam sobreviver a fechar o programa e, de preferência, acompanhar a foto quando ela muda de pasta.

## Decisão

- Arquivo de ajustes ao lado da foto: nome da foto mais `.revela` (ex.: `foto.ARW.revela`), formato próprio com número de versão.
- Gravado a cada mudança, com uma pequena espera para juntar mudanças seguidas; gravação atômica (arquivo novo e troca).
- Pasta sem escrita: o arquivo vai para a pasta de dados do Revela, indexado pelo caminho e pelo conteúdo da foto.
- Desfazer/refazer vale enquanto a foto está aberta.
- Catálogo com banco e miniaturas na v0.2; XMP depois.

## Alternativas

| Alternativa | Por que não |
|---|---|
| Só catálogo (banco) | Os ajustes se perdem quando a foto muda de disco ou de computador. |
| XMP desde já | Formato de outros programas; os nossos ajustes não cabem neles sem perda. |

## Consequências

Um arquivo de versão mais nova não é sobrescrito por uma versão antiga do Revela. Fotos com o mesmo nome em pastas diferentes têm arquivos separados.
