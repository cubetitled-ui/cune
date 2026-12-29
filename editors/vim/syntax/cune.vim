if exists("b:current_syntax")
  finish
endif

syn keyword cuneKeyword import pub enum class trait impl extern fun let const var new or err return fail break continue defer switch for in if else as while arena self
syn keyword cuneConstant true false null
syn keyword cuneType int float bool str Path File Error Map Channel
syn keyword cuneBuiltin print println eprint assert format openFile spawn join gc core
syn match cuneModule /\b\(fs\|io\|sys\|math\|time\|rand\|path\|json\|toml\|csv\|ffi\)\ze\./

syn region cuneComment start="//" end="$" contains=NONE
syn region cuneBlockComment start="/\*" end="\*/"
syn region cuneString start=+"+ skip=+\\\\\|\\"+ end=+"+

syn match cuneNumber /\b0[xX][0-9a-fA-F_]\+\|\b0[bB][01_]\+\|\b0[oO][0-7_]\+\|\b[0-9][0-9_]*\(\.[0-9][0-9_]*\)\?\([eE][+-]\?[0-9_]\+\)\?\b/
syn match cuneOperator /[-+*/%=<>!&|^~?:]\+/

hi def link cuneKeyword Keyword
hi def link cuneConstant Constant
hi def link cuneType Type
hi def link cuneBuiltin Function
hi def link cuneModule Function
hi def link cuneComment Comment
hi def link cuneBlockComment Comment
hi def link cuneString String
hi def link cuneNumber Number
hi def link cuneOperator Operator

let b:current_syntax = "cune"
