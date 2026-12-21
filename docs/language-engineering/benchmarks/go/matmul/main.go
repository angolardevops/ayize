package main

import "fmt"

func main() {
	n := 120; a := []float64{}; b := []float64{}
	for i := 0; i < n*n; i++ { a = append(a, float64(i%13)); b = append(b, float64(i%7)) }
	c := make([]float64, n*n)
	for i := 0; i < n; i++ { for k := 0; k < n; k++ { aik := a[i*n+k]; for j := 0; j < n; j++ { c[i*n+j] += aik * b[k*n+j] } } }
	s := 0.0; for _, v := range c { s += v }; fmt.Printf("%.1f\n", s)
}
