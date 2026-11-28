# OCR models

PaddleOCR models as shipped by RapidOCR (`rapidocr-onnxruntime` 1.4.4, the
same files the Python build uses), compiled into the Rust exe:

| File | Model |
|---|---|
| `ch_PP-OCRv4_det_infer.onnx` | PP-OCRv4 text detection |
| `ch_ppocr_mobile_v2.0_cls_infer.onnx` | text direction (0 / 180 degrees) |
| `ch_PP-OCRv4_rec_infer.onnx` | PP-OCRv4 recognition (Chinese + Latin; the character list is in the model's metadata) |

License: Apache-2.0 (PaddlePaddle/PaddleOCR, RapidAI/RapidOCR).
