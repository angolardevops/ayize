" Ayize language syntax for Vim/Neovim
" File: syntax/ayize.vim
" Language: Ayize (.az)
" Maintainer: Walter Angolar <angolar.devops@gmail.com>
" URL: https://github.com/angolardevops/ayize
" License: MIT

if exists('b:current_syntax')
  finish
endif
let b:current_syntax = 'ayize'

" ── AI-native keywords (cor distinta — o que define a identidade da linguagem)
" `finetune` é a grafia antiga de `train` (W0030)
syn keyword ayizeAITrain  train finetune
syn keyword ayizeAIInfer  infer embed
syn keyword ayizeAIOn     on

" ── Controlo de fluxo
syn keyword ayizeControl  if else for in while loop break continue return match defer select

" ── Declarações
syn keyword ayizeDecl     fn let mut enum type contract extern import

" ── Concorrência (CSP-style)
syn keyword ayizeConcur   spawn chan pipeline with is as

" ── Tipos AI de primeira classe
syn keyword ayizeAIType   Tensor Dataset Model TrainResult Classifier Generator
syn keyword ayizeAIType   Embedder KnowledgeBase Retriever Agent Tool Tokens
syn keyword ayizeAIType   Checkpoint Adapter Example

" ── Tipos primitivos
syn keyword ayizeType     int float f32 f64 i32 i64 bool string char
syn keyword ayizeType     tensor dyn list set dict Result Option error

" ── Constantes
syn keyword ayizeConst    true false nil

" ── Comentários
syn match  ayizeLineComment    "//.*$"
syn match  ayizeDocComment     "///.*$"
syn region ayizeBlockComment   start="/\*" end="\*/"

" ── Strings com interpolação
syn region ayizeString         start='"' end='"' skip='\\"'
                               \ contains=ayizeStringEscape,ayizeInterp
syn match  ayizeStringEscape   '\\.'                   contained
syn region ayizeInterp         start='\${' end='}'     contained
                               \ contains=@ayizeTop

" ── Números
syn match  ayizeFloat    '\<[0-9][0-9_]*\.[0-9][0-9_]*\([eE][+-]\?[0-9]\+\)\?\>'
syn match  ayizeFloat    '\<[0-9][0-9_]*[eE][+-]\?[0-9]\+\>'
syn match  ayizeInt      '\<[0-9][0-9_]*\>'

" ── Operadores nativos
syn match  ayizeMatMul   '@\ze[^=]'
syn match  ayizePipe     '|>'
syn match  ayizeArrow    '\(->|<=\|=>\|<-\)'
syn match  ayizeRange    '\.\.\(=\)\?'
syn match  ayizePower    '\*\*'

" ── Funções (declaração e chamada)
syn match  ayizeFuncDef  '\bfn\s\+\zs[a-zA-Z_][a-zA-Z0-9_]*\ze\s*('
syn match  ayizeFuncCall '\b[a-zA-Z_][a-zA-Z0-9_]*\ze\s*('

" ── Args nomeados: label: value
syn match  ayizeNamedArg '\b[a-zA-Z_][a-zA-Z0-9_]*\ze\s*:\s*[^:]'

" ── Shebang
syn match  ayizeShebang  '^#!.*'

" ── Cluster para interpolação
syn cluster ayizeTop contains=ayizeAITrain,ayizeAIInfer,ayizeAIOn,ayizeControl,
            \ayizeDecl,ayizeConcur,ayizeType,ayizeAIType,ayizeConst,
            \ayizeFloat,ayizeInt,ayizeMatMul,ayizePipe

" ── Ligação de cores (usa grupos padrão + grupos dedicados AI)
hi def link ayizeAITrain       Statement
hi def link ayizeAIInfer       PreProc
hi def link ayizeAIOn          Operator
hi def link ayizeControl       Conditional
hi def link ayizeDecl          Keyword
hi def link ayizeConcur        Special
hi def link ayizeAIType        Type
hi def link ayizeType          Type
hi def link ayizeConst         Constant
hi def link ayizeLineComment   Comment
hi def link ayizeDocComment    SpecialComment
hi def link ayizeBlockComment  Comment
hi def link ayizeString        String
hi def link ayizeStringEscape  SpecialChar
hi def link ayizeInterp        PreProc
hi def link ayizeFloat         Float
hi def link ayizeInt           Number
hi def link ayizeMatMul        Operator
hi def link ayizePipe          Operator
hi def link ayizeArrow         Operator
hi def link ayizeRange         Operator
hi def link ayizePower         Operator
hi def link ayizeFuncDef       Function
hi def link ayizeFuncCall      Function
hi def link ayizeNamedArg      Identifier
hi def link ayizeShebang       Comment

" Destacar `train`/`finetune`/`infer`/`embed` com cor especial se o terminal suportar
if has('termguicolors') && &termguicolors
  hi ayizeAITrain guifg=#C792EA gui=bold
  hi ayizeAIInfer guifg=#82AAFF gui=bold
  hi ayizeAIOn    guifg=#C792EA
endif
