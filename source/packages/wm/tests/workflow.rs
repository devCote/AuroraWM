use serde_yaml::Value;

#[test]
fn workflow_has_read_only_validation_jobs() {
  let source = include_str!("../../../.github/workflows/build.yml");
  let workflow: Value = serde_yaml::from_str(source).unwrap();
  let triggers = workflow["on"].as_mapping().unwrap();
  assert!(triggers.contains_key("pull_request"));
  assert!(triggers.contains_key("schedule"));
  assert_eq!(workflow["permissions"]["contents"].as_str(), Some("read"));
  let windows = &workflow["jobs"]["windows"];
  let modes = windows["strategy"]["matrix"]["mode"].as_sequence().unwrap();
  assert_eq!(modes, &[Value::from("Full"), Value::from("Release")]);
  assert!(workflow["jobs"]["security"]["steps"].is_sequence());
}
