package main

// Servidor "hello" idiomático: net/http da biblioteca padrão.
import ("net/http"; "os")

func main() {
	http.HandleFunc("/", func(w http.ResponseWriter, r *http.Request) { w.Write([]byte("hello")) })
	http.ListenAndServe(os.Args[1], nil)
}
