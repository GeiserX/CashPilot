# Worker 3.x `/data` Fixtures (Matrix Row 7)

## `worker_3_7_0/`
Generated from the published 3.7.0 worker image on Colima using a throwaway container:

- Image: `drumsergio/cashpilot-worker:3.7.0` (`sha256:19a4f7df51e4f6ae5acb0a9c5156a7ee0a8c6c607312d03b4d7e5318f907719d`)
- Command:
  ```
  docker run --name cp-b17b-worker-fixture-370 --entrypoint python \
    drumsergio/cashpilot-worker:3.7.0 -c "
  from app import worker_api
  worker_api._load_or_create_client_id()
  "
  docker cp cp-b17b-worker-fixture-370:/data/.worker_id rust/crates/store-worker/tests/fixtures/worker_3_7_0/
  docker rm -f cp-b17b-worker-fixture-370
  ```
- Contents:
  - `.worker_id`: `181a3e2454e64b0d960f84b21c0009b2` (mode `0600`)
  - `.worker_key`: generated at test setup into the temporary directory from a neutral label (`worker-fixture-3.7.0`) so no credential-like literal is committed.
