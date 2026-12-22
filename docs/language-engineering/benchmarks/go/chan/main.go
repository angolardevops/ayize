package main

import "fmt"

func main() {
	c := make(chan int64)
	go func() { for i := int64(0); i < 100000; i++ { c <- i }; close(c) }()
	var s int64; for v := range c { s += v }; fmt.Println(s)
}
