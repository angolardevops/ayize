# mandelbrot escalar 200x200, máx. 50 iterações
def main():
    count = 0
    for py in range(200):
        for px in range(200):
            cx = px * 3.0 / 200.0 - 2.0
            cy = py * 2.0 / 200.0 - 1.0
            x = y = 0.0
            k = 0
            while k < 50 and x * x + y * y <= 4.0:
                x, y = x * x - y * y + cx, 2.0 * x * y + cy
                k += 1
            if k == 50:
                count += 1
    print(count)


main()
