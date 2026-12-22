package main

import ("fmt"; "strconv"; "strings")

func main() {
	parts := []string{}; for i := 0; i < 100000; i++ { parts = append(parts, "ab"+strconv.Itoa(i%10)) }
	s := strings.Join(parts, ","); fmt.Println(len(s)); fmt.Println(len(strings.Split(s, ",")))
}
