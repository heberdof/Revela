# 0007 Os Ajustes num arquivo ao lado da foto

Data: 2026-12-20
Status: aceita (Q15); o lugar do arquivo mudou na ADR 0012

## Contexto

O original nunca muda. Os Ajustes precisam sobreviver a fechar o programa e, de preferência, acompanhar a foto quando ela muda de pasta.

## Decisão

- Arquivo de ajustes ao lado da foto: nome da foto mais `.revela` (ex.: `foto.ARW.revela`), formato próprio com número de versão.
- Gravado a cada mudança, com uma pequena espera para juntar mudanças seguidas; gravação atômica (arquivo novo e troca).
- Pasta sem escrita: o arquivo vai para a pasta de dados do Revela, indexado pelo caminho e pelo conteúdo da foto.
  - O nome do arquivo vem do caminho da foto, e dentro dele está de que foto ele é (`photo`: o tamanho dela e o hash dos primeiros 64 KiB). Dois cartões montados no mesmo lugar, com fotos de mesmo nome, têm arquivos separados.
  - Um arquivo deixado por uma versão que não dizia a foto é achado no mesmo nome e abre como antes. Como ele pode ser de outra foto, ganha uma cópia (`.unread`) na primeira mudança, e o novo passa a dizer de qual foto é.
  - Foto movida: leva os ajustes que estão ao lado dela. Os da pasta de dados são achados só pelo caminho: a foto abre sem eles, sem aviso, e eles continuam guardados. Voltando a foto ao lugar, voltam os ajustes.
- Desfazer/refazer vale enquanto a foto está aberta.
- Catálogo com banco e miniaturas na v0.2; XMP depois.

## Alternativas

| Alternativa | Por que não |
|---|---|
| Só catálogo (banco) | Os ajustes se perdem quando a foto muda de disco ou de computador. |
| XMP desde já | Formato de outros programas; os nossos ajustes não cabem neles sem perda. |

## Consequências

A janela não espera o disco: os ajustes e os desenhos das máscaras são gravados por uma thread só, na ordem em que foram pedidos; se vários ajustes da mesma foto esperam, só o último é gravado. Quem lê ou grava os ajustes de uma foto espera antes o que está na fila dela, e o Revela só termina com a fila vazia. As marcas ainda são gravadas na hora.

Um arquivo de versão mais nova não é sobrescrito por uma versão antiga do Revela. Ajustes que não puderam ser gravados são tentados de novo quando a foto é aberta outra vez, quando se cola nela e quando se pede para fechar a janela. Se nesse meio-tempo outro mudou a foto, vale o que o outro fez, e os desta janela vão para uma cópia (`.unread`) ao lado. O mesmo vale se o que está lá é de uma versão mais nova ou não pode ser lido. Fotos com o mesmo nome em pastas diferentes têm arquivos separados.

Uma máscara encontrada pelo programa (o Céu, Pessoa ou Assunto) tem o desenho num arquivo à parte, junto do arquivo de ajustes: o nome dele, mais um número de 16 letras e `.map` (um PNG cinza de 8 bits, do tamanho da foto em pé). O número é o hash do conteúdo, e por isso um arquivo cortado ou trocado é percebido. O desenho é da foto como ela estava aberta: a correção da lente da câmera leva os pontos da foto para outro lugar, às vezes sem mudar o tamanho dela, e por isso a máscara guarda `corrected = true` quando ela foi encontrada com essa correção. Quando os ajustes deixam de citar um desenho, um arquivo vazio com o mesmo nome e `.unnamed` no fim guarda a hora daquele momento; se eles foram trocados por fora (uma pasta sincronizada, uma cópia de segurança), a hora é a da primeira abertura em que o Revela vê o desenho sem dono. O desenho só é apagado, ao abrir a foto, trinta dias depois dessa hora: até lá, desfazer (nesta janela, em outra ou depois de uma colagem) pode trazer a máscara de volta. Com a correção trocada, a máscara não é aplicada, nem na janela nem no arquivo exportado, e o painel diz por quê.

Se a foto já tem ajustes ao lado e a pasta passa a recusar a gravação, os novos vão para a pasta de dados com o que estava junto da foto, ajustes e marcas (`came_after`; vazio, quando não havia arquivo). Enquanto os ajustes de lá forem os mesmos, valem os da pasta de dados; quando a pasta volta a aceitar, a mudança seguinte os leva para junto da foto. Uma estrela ou uma cor dada em outro computador não muda os ajustes: os daqui continuam, e de cada marca vale a que mudou lá, ou então a daqui. Se a mesma marca mudou nos dois lugares, vale a do cartão, e o arquivo daqui ganha cópia. Se os ajustes do cartão mudaram, vale o arquivo dele. Tirar também é mudar: tirada a última marca, ou desfeito tudo, o arquivo do cartão some, e a falta dele vale como um arquivo vazio; a marca tirada lá não volta. Há um limite: ajustes mudados lá e postos de volta exatamente como estavam contam como não mudados, e os daqui continuam. São comparados os ajustes, e não a hora, que pode vir de um relógio errado, nem um hash, que mudaria numa versão com um controle a mais. As versões até a 0.5.0 não escrevem `came_after` e o ignoram ao ler. Ajustes que não foram os mostrados nunca são apagados sem cópia: ficam com `.unread` no fim do nome. O mesmo vale para o que mudou por fora com a foto aberta (outra janela, outro computador, uma pasta sincronizada): antes de gravar por cima do que não leu, o Revela guarda a cópia. Quando duas janelas se alternam na mesma foto, fica uma cópia de cada uma, com o último passo dela: a cópia do passo anterior da mesma janela sai quando a nova está inteira, porque sozinha a janela também não guardaria aquele passo no disco. Isso só vale para o que o Revela sabe que foi a mesma janela que escreveu, na mesma vez em que o programa está aberto, e só enquanto a cópia está como ele a deixou.

A versão escrita num arquivo é a menor que um programa precisa conhecer para ler tudo o que há nele: 1 sem máscara encontrada, 2 com o Céu, 3 com Pessoa, 4 com Assunto. Cada tipo novo de máscara encontrada ganha o número seguinte. Assim um Revela mais antigo recusa só os arquivos que não entenderia, e abre os outros.

Um controle que o Revela ganhar sem mudar a versão do arquivo não se perde num Revela que não o conhece: ao gravar, ele escreve de volta o que não entendeu, no mesmo lugar do arquivo, também na pasta de dados e no `came_after`. O que não cabe mais (algo de uma máscara ou correção que mudou ou saiu, ou de um look retirado ou trocado por outro) fica numa cópia `.unread`. Um controle novo que cite o arquivo de um mapa pede versão nova do arquivo, porque a limpeza só conhece os mapas das máscaras. A versão 0.5.0 e as anteriores não fazem isso.

Um arquivo de ajustes que não pode ser lido nunca é sobrescrito. Se o Revela leu o arquivo e não entendeu o que há nele (danificado, vazio, que não é texto), na primeira mudança (um ajuste ou uma marca), ele é guardado inteiro no mesmo lugar, com `.unread` no fim do nome (`.unread-2` e assim por diante, se já houver um), e a foto segue com um arquivo novo. O Revela nunca apaga esses arquivos. Enquanto um deles existir, nenhum desenho de máscara daquela foto é apagado: quem recuperar o arquivo recebe as máscaras também. Uma cópia que pode ser lida segura só os desenhos que ela cita. O arquivo ilegível só sai do lugar quando o novo está inteiro: uma queda no meio não o esconde. Se a primeira mudança foi uma marca dada antes de abrir a foto (na Biblioteca, por exemplo), o arquivo novo leva `kept_aside = true`, e o Revela avisa ao abrir a foto, até os ajustes dela mudarem. Se não der para guardá-lo, a mudança não é escrita, e o Revela avisa.

Se o arquivo nem chegou a ser lido (sem permissão, falha do disco ou da rede), ele pode estar bom: nada é movido nem escrito, e o Revela avisa que a mudança não foi guardada. Se isso acontece ao abrir a foto, os ajustes feitos nela só são guardados depois de abri-la de novo.
