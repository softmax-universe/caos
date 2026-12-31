## Stores written by the single-file-WAL engine (commit d8841d8): `(name, base64 zlib)` per file.
## Generated once by that engine; do not edit.

type LegacyFile* = tuple[name, data: string]

const LegacyV1*: seq[LegacyFile] = @[
  ("index.snap",
   "eJwL8gw2ZGBgYGSAgMMMSEAAQoHlmizv1nvmeE6dzZSRy/hwuy1IjImBeACzQA2NpgVgZEDYV8aAzgHxV+y/+Wqu4o" &
   "SCue7MU7Y66ayse2Bw8afE7nDBQOeMXRdfhCHM+g8ESEZLQig1ZCtQTGbgL0pNK9bPSE1MKdbPTczMI9aqm6kzOH9F" &
   "Z7z8urTC6INL1UoA9Ck+zw=="),
  ("pack_delta.000001.slab",
   "eJwLCvA2ZAACSRBesf/mq7mKEwrmujNP2eqks7LugcHFnxK7wwUDnTN2XXwRxkAA5KSmJyZXKpQZKiSlpuUXpSoU5y" &
   "UWFGfkl9y3cV5S9PO5/+LZhz1ecasfgdkqAcJ/Vl1pKwsK/D3BW3rxdq7Qia8OZMa8qdK5tiwzxW3y6dmSxNuamFaS" &
   "WgS3dLWQsePcos5EmRNB+dZZXbcB6LFGHg=="),
  ("handles.wal",
   "eJwLCvcxZGBg8OJiYGAC0owMEFDGAAcr9t98NVdxQsFcd+YpW510VtY9MLj4U2J3uGCgc8auiy/CkHSBgOSii3+ZXb" &
   "ZPDT42PWyJesUPDagNnty4bOAvSk0r1s9ITUwp1s9NzMwjZGGT5d16zxzPqbOZMnIZH263xeGF1wg3/Vl1pa0sKPD3" &
   "BG/pxdu5Qie+OpAZ86ZK59qyzBS3yadnS6I5S6Jw0b2Piw8ErSlWf7DPYvLPDQBzFFgQ"),
  ("cells.slab",
   "eJwDAAAAAAE="),
]

const LegacyV5*: seq[LegacyFile] = @[
  ("index.snap",
   "eJzt2WdUk1kaAOAvIFKkdxQIJSA1FJHepBgCSAkSQIpggBC69D50FZAqPUCULopAAFE6CgIqovQmQ+9KF6k77u6Zcd" &
   "wzZzxnf+yPzfPju+3c93vv/fleBNxIAgAAEuCfQJHAvzvfPrTf9cf5K+wUB7fYuZp/bS3L4Cz9NkcE/DXQX7R8P7R/" &
   "te+/AfoujjfwwwAE5j/Pg5DUJNM/J0QtJXyJHWCWM5Dh02MXV70MYQCRwX7fcPIbjUdjKFXddO5V5wBtDafMxPQODc" &
   "wsZtj5KDCHOreqLh/058SJGNALStOijyD0L1Bab1dErg5KcBR3UXnlLF7mUhm4rbcF/Cn6dzlTgr47+hviNKkWlhLy" &
   "+Qyh/Fh66eNh+RX10CdfizT3+1+97+tS/mPbD1FY/9XwfX8Dv9/C74mCHIj+vR4mDQCSvy1S0QCA3GsA+NwGAJ6NAP" &
   "CLGwA4jwIAXB0AKKYBgJQUAK48AAApAQAQ5gaAs7+Nw3YBAgICAgICAgICAgICAgKC/xegv5v/mZLLH3UiMhsxjKsz" &
   "xtUO9E2ItqIiBiMvb2Tk5oqA3dC30UChJHQxej6YECQa6mJqpxGkLnxDD2kOhcI9xa85+d+wkZK3cUBfkBTgNjXRu/" &
   "ItJvEPSX33D6K/O9zfFYB+PPNPlG7+ozDDCvw8EEDk6wkUbmI/vES8fLoxLJ0wZ6TnLXdSWSKBkFJd1GlWpAui8iyt" &
   "PC1F12NHc7goINZ+dGDh5RY3ZEtpTZZlm6E98VaIzrBwHnQnHOGFf/3BhYqtXwnGRPdJzWMGsb43NkIlW0rdvHYpvh" &
   "e+LqJ7PxpXvXhQKRSffJVYfiSyQQkaAXVo6J0mIbEYMtyHPgiO2dBxm6T1rK9xNB7H9YUxQ7/wgJFU5uCgetTBwTYL" &
   "vdb6h23D8Y7zvfNtLZy3h3Y/qsQxeBXq4mvFuSFEFjEHKVcmsOTK2IZkCjhHg+9u7WCU/DlGa3l2Ua44Xvz0UETIY9" &
   "pxtVTsZwtbVYUUbVmr2IDDiAKJi2ba42dYOLILcK0nW86tu/RkvogCigY6d8XPpySu1+Kr7spt4CxYqp3USrx1tNIV" &
   "hhFGjyfds5qFirBlM9VGfJolS+4GkpqtxPnVPdNRfCIYJl4BG95Tq2eWJeJ6nuqPwGcGZ4EdOGRN57XLzuX8ihqpzu" &
   "bi5DVY6YvZiaYs2JvRl/OIbT/Tj9kmbrWV5FV4XTs46mqkKUZDDGY3KrcxgNBHKKH7702wfxH8lLzm7QyB6oqhJXw4" &
   "AkmOxeylVef3JvN6kjYr5L2XSaUEXDTsUXFfl4oqrtOuelx48bEcbdISpdDGVn4hVtS6+aGpSe1HO/u7vE6bzOCD4O" &
   "MJjuBS+sxtUZfjrUhEUVo+ZP89a72fqd3t+bsNMTYyGFRYPLaYMsmRhaa10ntJxH+wQKCblpRYNMqAq0Knu7sw4MGG" &
   "tlxZ+MbmTjkT7HpLWTUFKY6u0rfYKfNjoESLfyC/wnpeWPbGgTqvk4sZCt7PmQgRMV97jWKcMwTjwxOdDyMqcSmmWi" &
   "vwpxOBcqrRCne8FnYLfWx56uOyeHKzeMSZnKe/MMnmOXnqp5NvLTbO5up5CtishyPK5Ld/Xeb3YlPGLQfMvr6ykFUw" &
   "wVvgbED2eMKnQpaIeiTqWKvqtbr/U9uz2tnaWMjcfhlp5Q0Gyri5gLJH7pu/2B6S3StECy/e3S86UVPIRx8EbEtGey" &
   "tJ8PKLClr6nmRPPFfgI+nOuJVzutHbbO8Dd+g9ho0YhqniGqfjBZ8safM5XWjIBoVliqQKc9ZnmRmWYkc0fLqCK3SQ" &
   "Y3Ud5740or6rdknfgUlF8UCoTFyh6p0yV3u/WQuTpn2xDI9Dxqtcmaqo0IL33PDWaP3gE98BHLebuT6cTaH8xbsxR9" &
   "O8i31Jy7uX5/aJvWLikudrYo173mfFt4e5ZdAwC6vGZvPOjkFv5Ngx66T/oqV2Ni7UXfr42pmFsosJ85DgIj4d65Hc" &
   "w/fR4/6Z9zxMMZB81wWe55ntJSuxYLCJGBgrnp/gYP/WrGcYVTE6iZivv2SR1B+Dd1/YS0K7CgrJj/u+DJgRrj6d0+" &
   "uY1z54eI79Cx7e01nXVbs1lq+/0/bceq9T+XDXRFi1XYDcIhWchz9KQ/Gbzt2UDuGqL99jLIP6EmEnRqnXucwUrfYy" &
   "Wgc6V/QXxuRkSROfWSbE92ie5zPFnC4Kk7t1oEa5Fr2uGleeHQgmKVjyEV4WkuptUp+6ddNBECvK3v0wgjGUX9AwlW" &
   "b/BArUaS/OlfMH0g5FWym6F6Teupumi4zoewHt9i8YqJmIiiYibk+EpHUxN3VET6VuJdsl19t0efa/26T1KtcZAy2R" &
   "AuWwo5tM6GeqHXv1n9V1gt5QtaVp3WbF6t86wyhmahnE1Oiwgb8+Hq9F/p41uPxU2kiIj2XUVramimGO/lrbVwi6nY" &
   "szgpcK5GU5fQwkb+DHQ0hdL7bg3k62G+Y7VCSt28do5A6L62a6XaoNSGigHgj37L7Pu/hmh6HLoY0Vc2ZyvZSq4zze" &
   "e1VtJuUC8lhZI1dlZZiDYnUiFVnOz7m0n/rWpA7qQUL7iuE2q2fPNrA0Rd3REkSRoDHhbOYGO0TVbeXaeovHhSNyYq" &
   "W8Gn2Qo85xVtJ9d3ji/KJoeg9ZDrDc5qeG/ME07S+sxleslpCrRDt7BvpR5Hlab40TOq2Bg0D7JJdPfspheg8gM5P5" &
   "hXpw98c98rSa71wMfK9MXb9WrTiv7dPfyKdqXi/XjfbKn52tm2WnIc3/CivzbxrD1Zj5gxtalC/ce4YfeMwvXKLLtl" &
   "TkJ9FbIujGib6o/TD20boNfJ44aii8uWnSkPzcVa7uL5EDlMadmR91sHRVZz+YGcCm8lKSSNRWl3DWjkvzDJmOi1xg" &
   "2eQ7qow3yZzGOTxY/IPOTBeNthMTcdYJB77DjTxqV9ILbJr59GWLlEFv9BZ3ztPwgmNbDkUR4Wk6jy6vfOq1UmyGTM" &
   "cU5SvtJqLNVyTUSkXltc34p93QND+kkxqfbF+irh9xQqo7vrINKdShvNx5RKpBonvB8oGAO+3U2eBUN7IerJ1Ko0ii" &
   "sssE3Wo1OWONFYRe+uFn0SN/HqU6BwSbxvNrL22efCCr9evqRWLeOGnEa55eltckd6z2LXkSmcVxqjBsFSlHBkHSwt" &
   "S8OAcedyVqFCqtUPdNVocpwNaNjyuPBgetwksQCK7clrZMQR9hG9eXfblsFLbBHoetxVN8MuO7kxwk/aJBNRTD9gGL" &
   "wffTXiWHPufmgUn4kruG1/LF73D2GbW5HSndr1mpzzW9bcF03wfbSHr/Wby0Rcn47q/Jm6IcGT37rHqBkVBcNizmTq" &
   "psYojNhs8CWiHQ7BK6h3iYlp627GqT/L5uxQMKrTlji6MnTFzGPIOH/aj0UpiTFqPfu9kNbc+aPWGurhLFOf9AKQQY" &
   "3JduUAVH59Ven7ZdPZ+SeK5k0sghAoTEAf97IIDE0wMlZgOclhAXl5aS+pk3LWQAC1nClYOTvCAnRcnC5yP/AEhp0g" &
   "I="),
  ("pack_delta.000001.slab",
   "eJwLCvA2ZAACCRA+wzzN5ID4Cs5nM7QWdwuZ/bth9dq5Yf3PZa6/rhy/ePmkHQMBkJOanphcqVBmqlCeX5RdXJCYnK" &
   "qQk5qY9uDV2qOzte6rpvl1V3y5XrQdxdKF/Afu2s7ZYvhpcfV75hKhr2ILnFOu1DFl6WxdE5y5cHET8ZYmppWkFikU" &
   "5yUWFGfkl7TWLDc71qDgfG/zhyx32wP+AHu9R70="),
  ("handles.wal",
   "eJwLCvcxZGBgUABiJiBmZEADEEHGDInUjM/PTV1W2t3SUtnEltwK1WfFiF0fkM+YwcCRqJ+Zl5OZl4osDqdF7PQ0nS" &
   "MOP3xyqaQpLXs21EQvLlQTSxE6zjBPMzkgvoLz2Qytxd1CZv9uWL12blj/c5nrryvHL14+aYfmDom3x2y2PeB5fGbB" &
   "XdFzsyNWnobaIMuPywam8mKGs5O/ZX9e86J1ntFGpi+lFWFQTd4C+DSxFhcl6ycysBkaGJiZmBBy5x21Dak21z7LKO" &
   "x/cHD1DLmVOHz+CuHzhfwH7trO2WL4aXH1e+YSoa9iC5xTrtQxZelsXROcuXBxE5rDJBos9pju6PmwbfX/jskOeTwf" &
   "AK+ietk="),
  ("cells.slab",
   "eJyr87Kxycy0sgoOzs8Lck/yT3RJTjb0yfQry6wLS9fLjUh1qXHWTvILi9bT8yw2iMquTEo0sUrMSDc20lCMCPfzBQ" &
   "C4iBTT"),
]

const
  V1Before*  = "a8bfd9ea9d2190709d470394b5422ca97ee030d1f918bb5711514368bad1e856"
  V1After*   = "fcaad486765251fb904b1ba3b70a5591eac0695cec7a2cd6a669644693cb9b19"
  V5Leaf*    = "cc039634c017a809e6982aa38b1236fed83aeb4380aff9a645fad4c7d1d3c93e"
  V5After*   = "a10fc0dd3d9cb431f2a37bef037412f516a04364d47e026a2cb5ac5369a1a382"
