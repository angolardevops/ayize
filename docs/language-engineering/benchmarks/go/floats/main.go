package main

import "fmt"

func main() {
	count := 0
	for py := 0; py < 200; py++ { for px := 0; px < 200; px++ {
		cx := float64(px)*3.0/200.0 - 2.0; cy := float64(py)*2.0/200.0 - 1.0; x, y, k := 0.0, 0.0, 0
		for k < 50 && x*x+y*y <= 4.0 { t := x*x - y*y + cx; y = 2.0*x*y + cy; x = t; k++ }
		if k == 50 { count++ }
	} }
	fmt.Println(count)
}
