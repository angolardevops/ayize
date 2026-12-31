use super::*;

fn d(s: &str) -> Decimal {
    Decimal::parse(s).unwrap_or_else(|e| panic!("{s}: {e:?}"))
}

fn ok(r: Result<Decimal, Inexact>) -> String {
    r.map_or("Inexact".into(), |x| x.to_string())
}

const BIG: &str = "79228162514264337593543950335";

#[test]
fn soma_e_produto_sao_exactos() {
    assert_eq!(ok(d("0.1").add(d("0.2"))), "0.3");
    assert_eq!(ok(d("1.10").add(d("1.10"))), "2.20");
    assert_eq!(ok(d("19.99").mul(d("0.23"))), "4.5977");
    assert_eq!(ok(d("1").sub(d("1.00"))), "0.00");
}

#[test]
fn o_que_nao_cabe_e_erro_e_nao_se_arredonda() {
    // As três contas que o `rust_decimal` arredonda sem avisar.
    assert_eq!(d(BIG).add(d("0.4")), Err(Inexact));
    let tiny = d("0.000000000000001");
    assert_eq!(tiny.mul(tiny), Err(Inexact));
    assert_eq!(Decimal::parse("0.1234567890123456789012345678901234567890"), Err(ParseError::Inexact));
    assert_eq!(d(BIG).add(d("1")), Err(Inexact));
    assert_eq!(d(BIG).mul(d("2")), Err(Inexact));
}

#[test]
fn os_zeros_a_direita_saem_se_for_preciso() {
    let zeros = d("1.0000000000000000000000000000");
    assert_eq!(ok(d(BIG).sub(zeros)), "79228162514264337593543950334");
    assert_eq!(ok(zeros.mul(zeros)), "1.0000000000000000000000000000");
    // 2^90 * 5^40 / 10^40 = 2^50: o produto passa de 128 bits e só então se vêem os zeros.
    let five = d("0.9094947017729282379150390625"); // 5^40 / 10^28
    assert_eq!(ok(d("1237940039285380274899124224").mul(five)), "1125899906842624000000000000.0");
}

#[test]
fn ler_e_escrever() {
    for s in ["0", "1.10", "-0.5", "123456789012345678901234.5678", BIG, "0.0000000000000000000000000001"] {
        assert_eq!(d(s).to_string(), s);
    }
    assert_eq!(d("+7").to_string(), "7");
    assert_eq!(d("-0.00").to_string(), "0.00");
    for s in ["", ".", "1.", ".5", "1e3", "1_0", "1,5", " 1", "NaN", "inf", "--1", "1.2.3", "١"] {
        assert_eq!(Decimal::parse(s), Err(ParseError::Syntax), "{s:?}");
    }
    let lit = |s| Decimal::parse_literal(s).map(|x| x.to_string());
    assert_eq!(lit("1_000.50"), Ok("1000.50".into()));
    assert_eq!(lit("2e-4"), Ok("0.0002".into()));
    assert_eq!(lit("1.5E+3"), Ok("1500".into()));
    assert_eq!(lit("1e40"), Err(ParseError::Inexact));
    assert_eq!(lit("1e-29"), Err(ParseError::Inexact));
    assert_eq!(lit("0e999999999"), Ok("0".into()));
}

#[test]
fn a_escala_nao_conta_para_a_igualdade() {
    assert_eq!(d("1.1"), d("1.10"));
    assert_eq!(d("1.1").key(), d("1.10").key());
    assert!(d("-1.2") < d("-1.19"));
}

#[test]
fn os_modos_so_diferem_a_meio() {
    let all = |s: &str| Mode::NAMES.map(|(_, m)| ok(d(s).round(0, m)));
    //                             half_even half_up half_down up down ceil floor
    assert_eq!(all("2.5"), ["2", "3", "2", "3", "2", "3", "2"]);
    assert_eq!(all("-2.5"), ["-2", "-3", "-2", "-3", "-2", "-2", "-3"]);
    assert_eq!(all("2.51"), ["3", "3", "3", "3", "2", "3", "2"]);
    assert_eq!(all("-0.4"), ["0", "0", "0", "-1", "0", "0", "-1"]);
    assert_eq!(ok(d("1.5").round(2, Mode::HalfEven)), "1.50");
    assert_eq!(ok(d(BIG).round(2, Mode::HalfEven)), BIG);
}

#[test]
fn um_so_arredondamento() {
    // 0.05 * 0.5 = 0.025: arredondado a três casas e depois a duas, dava outro valor com 0.0249999.
    assert_eq!(ok(d("0.0249999").mul_round(d("1"), 2, Mode::HalfUp)), "0.02");
    assert_eq!(ok(d("1").div_round(d("3"), 4, Mode::Up)), "0.3334");
    assert_eq!(ok(d(BIG).div_round(d("1"), 5, Mode::Up)), BIG);
    assert_eq!(ok(d("0.000001").div_round(d("3"), 2, Mode::Up)), "0.01");
    assert_eq!(ok(d(BIG).mul_round(d("0.0000000000000000000000000001"), 2, Mode::HalfUp)), "7.92");
}

#[test]
fn potencias() {
    let p = |s: &str, n, dp| d(s).pow_round(n, dp, Mode::HalfEven).map(|x| x.to_string());
    assert_eq!(p("1.005", 360, 10), Ok("6.0225752123".into()));
    assert_eq!(p("0", 0, 2), Ok("1.00".into()));
    assert_eq!(p("-2", 3, 0), Ok("-8".into()));
    assert_eq!(p("0.1", 1000, 4), Ok("0.0000".into()));
    assert_eq!(p("10", 28, 0), Ok("10000000000000000000000000000".into()));
    assert_eq!(p("10", 30, 0), Err(PowError::Inexact));
    assert_eq!(p("1.00000001", 4_000_000, 2), Err(PowError::TooLong));
}

#[test]
fn conversoes() {
    assert_eq!(Decimal::from_float(2.675, 2).map(|x| x.to_string()), Some("2.67".into()));
    assert_eq!(Decimal::from_float(f64::NAN, 2), None);
    assert_eq!(Decimal::from_float(1e300, 2), None);
    assert_eq!(d("0.1").to_float(), 0.1);
    assert_eq!(d("5.00").to_int(), Some(5));
    assert_eq!(d("5.01").to_int(), None);
    assert_eq!(ok(d("-7").rem(d("3"))), "-1");
    assert_eq!(ok(d("7.5").rem(d("0.2"))), "0.1");
}

/// Contas com a resposta do `decimal` do Python, com 200 algarismos (`tools/oraculo.py`).
#[test]
fn as_contas_batem_com_o_python() {
    let cases = include_str!("../tests/oraculo.txt");
    let mut n = 0;
    for line in cases.lines().filter(|l| !l.starts_with('#')) {
        let (input, want) = line.split_once(" = ").unwrap_or_else(|| panic!("{line}"));
        assert_eq!(oracle(input), want, "{input}");
        n += 1;
    }
    assert!(n > 2000, "só {n} casos");
}
