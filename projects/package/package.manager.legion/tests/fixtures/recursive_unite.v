namespace app;

unite Expr {
    Zero

    [constructor]
    Num { value: i32 }

    [constructor]
    Add { left: Expr, right: Expr }
}

micro evaluate(expr: Expr) -> i32 {
    let mut result: i32 = 0
    match expr {
        case Zero: { result = 0 }
        case Num(value) if value == 17: { result = 20 }
        case Num(value): { result = value }
        case Add(left, right): { result = evaluate(left) + evaluate(right) }
    }
    return result
}

[main]
micro main() -> i32 {
    let zero: Expr = Zero
    return evaluate(Add(Num(17), Add(zero, Num(25))))
}
