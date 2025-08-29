target extended-remote :3333
set remotetimeout 2000

#symbol-file target/riscv32imc-unknown-none-elf/release/ch32v203-examples
file target/riscv32imc-unknown-none-elf/release/bms

monitor reset halt
