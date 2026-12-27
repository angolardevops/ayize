# matmul 512x512 float64 com o kernel do numpy: biblioteca contra biblioteca com az/tensor.az
import numpy as np

a = np.ones((512, 512))
b = np.ones((512, 512))
print((a @ b)[0, 0])
