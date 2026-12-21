fn main() {
    let mut count = 0;
    for py in 0..200 { for px in 0..200 {
        let cx = px as f64 * 3.0 / 200.0 - 2.0; let cy = py as f64 * 2.0 / 200.0 - 1.0;
        let (mut x, mut y, mut k) = (0.0f64, 0.0f64, 0);
        while k < 50 && x * x + y * y <= 4.0 { let t = x * x - y * y + cx; y = 2.0 * x * y + cy; x = t; k += 1; }
        if k == 50 { count += 1; }
    } }
    println!("{}", count);
}
