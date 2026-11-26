# 素材來源

`pro_buds.png`、`pro_case.png`（AirPods Pro 耳機與充電盒的旋轉動畫，一圈 96 格）轉自：

- karimdc5/Airpods-Popup-Windows-PC-（PodPop，MIT 授權）的 `src/podpop/assets/turntable/pro_buds.png`、`pro_case.png`。
  這兩張是 PodPop 用程式（signed distance field + ray marching，`scripts/render_turntable.py`）自己算出來的，不是 Apple 的圖片。

修改：Ovelo 以 `scripts/make_airpods_sprite.py` 把每格縮成 104 × 90（耳機）、104 × 80（充電盒），維持 12 × 8 的排列。

PodPop 的授權全文：

```
MIT License

Copyright (c) 2026 Karim

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

AirPods 是 Apple Inc. 的商標。PodPop 與 Ovelo 皆與 Apple 無關，也未經 Apple 認可。
