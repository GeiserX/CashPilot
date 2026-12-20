//! `get_deployment_spec` and `get_custom_images` against 3.x `app/database.py` on the same rows.
//!
//! `ORACLE` is what 3.x returned (`database.get_deployment_spec(slug, worker_id=...)` and
//! `database.get_custom_images(slug)`, after `init_db()`) for the rows in its `seed`.

use cashpilot_store_server::{OpenOptions, ServerStore};
use serde_json::Value;

const ORACLE: &str = r#"{
 "seed": {
  "deployment_specs": [
   [
    "own",
    1,
    "{\"env\": {\"A\": \"1\"}, \"custom_image\": \" img:1 \"}"
   ],
   [
    "own",
    2,
    ""
   ],
   [
    "own",
    3,
    "[\"not\", \"an\", \"object\"]"
   ],
   [
    "own",
    4,
    "{\"custom_image\": \"\"}"
   ],
   [
    "own",
    5,
    "{\"custom_image\": 5}"
   ],
   [
    "own",
    6,
    "{broken"
   ],
   [
    "own",
    7,
    "{\"custom_image\": \"plain/img\"}"
   ]
  ],
  "deployments": [
   [
    "own",
    "0123456789abcdef0123",
    "{\"env\": {\"LEGACY\": \"yes\"}}"
   ],
   [
    "leg",
    "0123456789abcdef0123",
    "{\"env\": {\"LEGACY\": \"yes\"}}"
   ],
   [
    "nocid",
    "",
    "{\"env\": {\"LEGACY\": \"yes\"}}"
   ],
   [
    "badspec",
    "fedcba9876543210ffff",
    "[1, 2]"
   ]
  ],
  "workers": [
   [
    10,
    "[{\"slug\": \"leg\", \"container_id\": \"0123456789ab\"}]"
   ],
   [
    11,
    "[{\"slug\": \"leg\", \"container_id\": \"0123456789a\"}]"
   ],
   [
    12,
    "[{\"slug\": \"other\", \"container_id\": \"0123456789ab\"}]"
   ],
   [
    13,
    "[{\"slug\": \"leg\", \"container_id\": \"0123456789abcdef0123\"}, \"junk\"]"
   ],
   [
    14,
    "not json"
   ],
   [
    15,
    "{\"slug\": \"leg\"}"
   ],
   [
    16,
    "[{\"slug\": \"nocid\", \"container_id\": \"0123456789ab\"}, {\"slug\": \"badspec\", \"container_id\": \"fedcba987654\"}]"
   ],
   [
    17,
    "[{\"slug\": \"leg\", \"container_id\": \"1123456789ab\"}]"
   ],
   [
    18,
    "[{\"slug\": \"leg\", \"container_id\": \"0123456789abcdef01234\"}]"
   ]
  ]
 },
 "specs": [
  [
   "own",
   1,
   {
    "env": {
     "A": "1"
    },
    "custom_image": " img:1 "
   }
  ],
  [
   "own",
   2,
   null
  ],
  [
   "own",
   3,
   null
  ],
  [
   "own",
   4,
   {
    "custom_image": ""
   }
  ],
  [
   "own",
   5,
   {
    "custom_image": 5
   }
  ],
  [
   "own",
   6,
   null
  ],
  [
   "own",
   7,
   {
    "custom_image": "plain/img"
   }
  ],
  [
   "own",
   8,
   null
  ],
  [
   "leg",
   10,
   {
    "env": {
     "LEGACY": "yes"
    }
   }
  ],
  [
   "leg",
   11,
   null
  ],
  [
   "leg",
   12,
   null
  ],
  [
   "leg",
   13,
   {
    "env": {
     "LEGACY": "yes"
    }
   }
  ],
  [
   "leg",
   14,
   null
  ],
  [
   "leg",
   15,
   null
  ],
  [
   "leg",
   16,
   null
  ],
  [
   "leg",
   17,
   null
  ],
  [
   "leg",
   18,
   null
  ],
  [
   "leg",
   19,
   null
  ],
  [
   "nocid",
   16,
   null
  ],
  [
   "badspec",
   16,
   null
  ],
  [
   "absent",
   10,
   null
  ],
  [
   "own",
   10,
   null
  ]
 ],
 "custom_images": {
  "own": {
   "1": " img:1 ",
   "7": "plain/img"
  },
  "leg": {},
  "absent": {}
 }
}"#;

#[test]
fn deployment_spec_and_custom_images_match_3x() {
    let oracle: Value = serde_json::from_str(ORACLE).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = ServerStore::open(dir.path(), OpenOptions::default()).unwrap();
    let seed = &oracle["seed"];
    store
        .with_connection(|conn| -> rusqlite::Result<()> {
            for row in seed["deployment_specs"].as_array().unwrap() {
                conn.execute(
                    "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted) VALUES (?1, ?2, ?3)",
                    rusqlite::params![row[0].as_str(), row[1].as_i64(), row[2].as_str()],
                )?;
            }
            for row in seed["deployments"].as_array().unwrap() {
                conn.execute(
                    "INSERT INTO deployments (slug, container_id, spec_encrypted) VALUES (?1, ?2, ?3)",
                    rusqlite::params![row[0].as_str(), row[1].as_str(), row[2].as_str()],
                )?;
            }
            for row in seed["workers"].as_array().unwrap() {
                let id = row[0].as_i64().unwrap();
                conn.execute(
                    "INSERT INTO workers (id, client_id, name, containers) VALUES (?1, ?2, ?3, ?4)",
                    rusqlite::params![id, format!("c{id}"), format!("w{id}"), row[1].as_str()],
                )?;
            }
            Ok(())
        })
        .unwrap();

    for case in oracle["specs"].as_array().unwrap() {
        let (slug, worker_id) = (case[0].as_str().unwrap(), case[1].as_i64().unwrap());
        let got = store.get_deployment_spec(slug, worker_id).unwrap();
        let want = Some(case[2].clone()).filter(|v| !v.is_null());
        assert_eq!(got, want, "get_deployment_spec({slug}, {worker_id})");
    }
    for (slug, want) in oracle["custom_images"].as_object().unwrap() {
        let got: serde_json::Map<String, Value> = store
            .get_custom_images(slug)
            .unwrap()
            .into_iter()
            .map(|(k, v)| (k.to_string(), Value::String(v)))
            .collect();
        assert_eq!(&Value::Object(got), want, "get_custom_images({slug})");
    }
}
