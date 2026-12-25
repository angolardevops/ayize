# juntar 100k pedaços e voltar a partir
def main():
    parts = [f"ab{i % 10}" for i in range(100_000)]
    s = ",".join(parts)
    print(len(s))
    print(len(s.split(",")))


main()
