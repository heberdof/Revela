# 0012 Os arquivos de ajustes numa pasta oculta

Data: 2026-12-21
Status: aceita; muda o lugar do arquivo da ADR 0007

## Contexto

Na v0.1, cada foto editada ganha um arquivo visível ao lado dela (`foto.ARW.revela`). Numa pasta com centenas de fotos, isso dobra o número de arquivos que a pessoa vê. Com a biblioteca, que guarda também as estrelas e as marcas, quase toda foto passaria a ter o seu arquivo.

## Decisão

- O arquivo de ajustes vai para uma pasta oculta `.revela` dentro da pasta da foto: `fotos/.revela/foto.ARW.revela`. Um arquivo por foto, com o mesmo formato e a mesma gravação atômica da ADR 0007.
- Os gerenciadores de arquivos e o `ls` escondem nomes que começam com ponto: a pasta mostra só as fotos. Copiar a pasta, para um backup ou um disco externo, leva os ajustes junto.
- O Revela ainda lê o arquivo ao lado da foto, deixado pela v0.1. Na próxima gravação, ele vai para a pasta oculta e o antigo é apagado.
- Pasta sem escrita: o arquivo continua na pasta de dados do Revela.

## Alternativas

| Alternativa | Por que não |
|---|---|
| Arquivo visível ao lado da foto (v0.1) | Polui a pasta. |
| Um banco central no usuário | Os ajustes não acompanham a pasta num backup, num disco levado a outro computador ou numa pasta renomeada. |
| Um só arquivo oculto por pasta | Uma gravação com defeito estragaria os ajustes da pasta inteira, e duas gravações ao mesmo tempo (a grade e a revelação) disputariam o mesmo arquivo. |

## Consequências

Uma foto movida sozinha para outra pasta perde os ajustes, como já acontecia com o arquivo visível, que também não ia junto. Quem procura os ajustes precisa mostrar os arquivos ocultos. Quem vigia a pasta das fotos ignora a pasta `.revela`.
