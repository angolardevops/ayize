set -e
apt-get update -qq
apt-get install -y -qq gcc-x86-64-linux-gnu g++-x86-64-linux-gnu libc6-dev-amd64-cross binutils-x86-64-linux-gnu >/dev/null
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc
export CC_x86_64_unknown_linux_gnu=x86_64-linux-gnu-gcc CXX_x86_64_unknown_linux_gnu=x86_64-linux-gnu-g++ AR_x86_64_unknown_linux_gnu=x86_64-linux-gnu-ar
export CARGO_TARGET_DIR=/out
cd /src/ayize-lang
rustup target add x86_64-unknown-linux-gnu
cargo build --release --locked --target x86_64-unknown-linux-gnu -p ayize-cli -p ayize-lsp --features ayize-cli/gpu
x86_64-linux-gnu-objdump -T /out/x86_64-unknown-linux-gnu/release/ayize | grep -o "GLIBC_[0-9.]*" | sort -uV | tail -1
cp /out/x86_64-unknown-linux-gnu/release/ayize /out/x86_64-unknown-linux-gnu/release/ayize-lsp /bin-out/
