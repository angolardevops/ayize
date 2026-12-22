package main

import "fmt"

func main() {
	n := 10000; c := make(chan int, n)
	for i := 0; i < n; i++ { go func(i int) { c <- i * 2 }(i) }
	s := 0; for k := 0; k < n; k++ { s += <-c }; fmt.Println(s)
}
