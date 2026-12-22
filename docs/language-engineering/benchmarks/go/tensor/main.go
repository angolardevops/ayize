package main

import "fmt"

// matmul ingénuo 512x512 (i-k-j), 1 goroutine — referência assimétrica para az/tensor.az
func main() {
	n := 512; a := make([]float64, n*n); b := make([]float64, n*n); c := make([]float64, n*n)
	for i := range a { a[i] = 1; b[i] = 1 }
	for i := 0; i < n; i++ { for k := 0; k < n; k++ { aik := a[i*n+k]; for j := 0; j < n; j++ { c[i*n+j] += aik * b[k*n+j] } } }
	fmt.Printf("%.1f\n", c[0])
}
