use data_model::{FromData, ToData};
use hardware::prelude::*;

#[test]
fn facade_graph_roundtrip() {
    let graph = Graph {
        resources: ResourceGraph::default(),
        tasks: TaskGraph {
            nodes: vec![TaskNode {
                id: TaskId(1),
                kind: TaskKind::Dispatch,
                shader: ShaderId(1),
                params: Default::default(),
                dispatch: Default::default(),
                objective: Objective::MaxThroughput,
                priority: Priority::Batch,
            }],
            edges: vec![],
        },
    };

    let json = data_text_json::data::to_json_string(&graph.to_data()).expect("serialize");
    let value = data_text_json::data::parse_data(&json).expect("parse");
    let decoded = Graph::from_data(&value).expect("deserialize");
    assert_eq!(graph, decoded);
}
