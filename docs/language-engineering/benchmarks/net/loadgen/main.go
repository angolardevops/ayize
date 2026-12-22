package main

// Gerador de carga HTTP/1.1 mínimo (só stdlib). Modos:
//   close     — uma ligação TCP nova por pedido ("Connection: close"): o único que o http.serve actual suporta
//   keepalive — C ligações persistentes
// Saída: JSON com pedidos, erros, req/s e latências p50/p90/p99/p99.9/max (µs).
import ("bufio"; "encoding/json"; "flag"; "fmt"; "io"; "net"; "net/http"; "os"; "sort"; "sync"; "time")

func main() {
	addr := flag.String("addr", "127.0.0.1:18081", ""); conc := flag.Int("c", 32, ""); dur := flag.Duration("d", 5*time.Second, "")
	mode := flag.String("mode", "close", "close|keepalive"); flag.Parse()
	req := "GET / HTTP/1.1\r\nHost: x\r\n"
	if *mode == "close" { req += "Connection: close\r\n" }
	req += "\r\n"
	var mu sync.Mutex; var lats []time.Duration; errs := 0
	deadline := time.Now().Add(*dur); var wg sync.WaitGroup
	for i := 0; i < *conc; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done(); var local []time.Duration; le := 0
			var c net.Conn; var br *bufio.Reader
			for time.Now().Before(deadline) {
				t0 := time.Now()
				if c == nil {
					var err error
					c, err = net.DialTimeout("tcp", *addr, 2*time.Second)
					if err != nil { le++; time.Sleep(time.Millisecond); continue }
					br = bufio.NewReader(c)
				}
				c.SetDeadline(time.Now().Add(5 * time.Second))
				if _, err := io.WriteString(c, req); err != nil { le++; c.Close(); c = nil; continue }
				resp, err := http.ReadResponse(br, nil)
				if err != nil { le++; c.Close(); c = nil; continue }
				io.Copy(io.Discard, resp.Body); resp.Body.Close()
				if resp.StatusCode != 200 { le++ }
				local = append(local, time.Since(t0))
				// O servidor pode pedir para fechar (ex.: o http.serve fecha ao fim de 1000 pedidos por
				// ligação): reconecta sem contar erro, como faria um cliente HTTP real.
				if *mode == "close" || resp.Close { c.Close(); c = nil }
			}
			if c != nil { c.Close() }
			mu.Lock(); lats = append(lats, local...); errs += le; mu.Unlock()
		}()
	}
	wg.Wait()
	sort.Slice(lats, func(i, j int) bool { return lats[i] < lats[j] })
	q := func(p float64) int64 { if len(lats) == 0 { return 0 }; return lats[int(p*float64(len(lats)-1))].Microseconds() }
	out := map[string]any{"mode": *mode, "conc": *conc, "dur_s": dur.Seconds(), "requests": len(lats), "errors": errs,
		"rps": float64(len(lats)) / dur.Seconds(), "p50_us": q(.5), "p90_us": q(.9), "p99_us": q(.99), "p999_us": q(.999), "max_us": q(1)}
	b, _ := json.Marshal(out); fmt.Println(string(b)); os.Exit(0)
}
