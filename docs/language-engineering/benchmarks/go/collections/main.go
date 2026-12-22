package main

import ("fmt"; "sort"; "strconv")

func main() {
	n := 200000; m := map[string]int{}
	for i := 0; i < n; i++ { m["k"+strconv.Itoa(i)] = i }
	s := 0; for i := 0; i < n; i++ { s += m["k"+strconv.Itoa(i)] }
	xs := []int{}; for i := 0; i < n; i++ { xs = append(xs, (i*7919)%n) }
	ys := append([]int(nil), xs...); sort.Ints(ys)
	fmt.Println(s); fmt.Println(ys[n-1])
}
