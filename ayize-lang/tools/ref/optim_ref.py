# Transcrição de torch.optim.adamw._single_tensor_adamw (torch 2.x; sem amsgrad, sem capturable,
# maximize=False) e de torch.optim.sgd._single_tensor_sgd (dampening 0, sem Nesterov).
import math
def lerp(a, b, w):  # torch.lerp: a + w*(b-a) para w < 0.5; b - (b-a)*(1-w) para w >= 0.5
    return a + w*(b-a) if w < 0.5 else b - (b-a)*(1-w)
def grad(w, c): return [2.0*(x-y) for x, y in zip(w, c)]
W0 = [0.5, -1.0, 2.0, 0.25]; C = [1.0, 0.5, -0.5, 0.0]
def adamw(lr=0.1, b1=0.9, b2=0.999, eps=1e-8, wd=0.01, n=3):
    w = W0[:]; m = [0.0]*4; v = [0.0]*4
    for step in range(1, n+1):
        g = grad(w, C)
        w = [x*(1-lr*wd) for x in w]
        m = [lerp(mi, gi, 1-b1) for mi, gi in zip(m, g)]
        v = [vi*b2 + gi*gi*(1-b2) for vi, gi in zip(v, g)]
        bc1 = 1-b1**step; bc2 = 1-b2**step
        ss = lr/bc1; bc2s = math.sqrt(bc2)
        w = [x + (-ss)*(mi/(math.sqrt(vi)/bc2s + eps)) for x, mi, vi in zip(w, m, v)]
    return w
def sgd(lr=0.1, mu=0.9, wd=0.01, n=3):
    w = W0[:]; buf = None
    for _ in range(n):
        g = grad(w, C)
        g = [gi + wd*x for gi, x in zip(g, w)]
        buf = g[:] if buf is None else [mu*b + gi for b, gi in zip(buf, g)]
        w = [x - lr*b for x, b in zip(w, buf)]
    return w
print("adamw", [repr(x) for x in adamw()])
print("adam ", [repr(x) for x in adamw(wd=0.0)])
print("sgd  ", [repr(x) for x in sgd()])
