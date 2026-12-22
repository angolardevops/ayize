package main

import ("fmt"; "os")

func main() {
	lim := int64(10000000 + len(os.Args) - 1)
	var acc, i int64
	for i < lim { acc = (acc + i*7) % 1000003; i++ }
	fmt.Println(acc)
}
