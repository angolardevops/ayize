// A única porta para o `lld`: liga um executável ELF em processo (AEP-0034, Fase 2).
#include "lld/Common/Driver.h"
#include "llvm/ADT/ArrayRef.h"
#include "llvm/Support/raw_ostream.h"
#include <cstring>
#include <string>

LLD_HAS_DRIVER(elf)

// Devolve o código de saída do `lld`. `args[0]` é o nome do programa. As mensagens vão para `errors`,
// cortadas se não couberem, e acabam sempre em `\0`.
extern "C" int ayize_lld_elf(const char *const *args, size_t count, char *errors, size_t capacity) {
    std::string text;
    llvm::raw_string_ostream stream(text);
    lld::Result result = lld::lldMain(llvm::ArrayRef<const char *>(args, count), stream, stream,
                                      {{lld::Gnu, &lld::elf::link}});
    stream.flush();
    if (capacity > 0) {
        size_t length = text.size() < capacity - 1 ? text.size() : capacity - 1;
        std::memcpy(errors, text.data(), length);
        errors[length] = '\0';
    }
    return result.retCode;
}
