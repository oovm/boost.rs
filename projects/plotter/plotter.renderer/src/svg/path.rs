//! 任意折线与曲线的路径命令数据，及其 SVG `d` 序列化。

use plotter_types::{Bounds, Point};

use super::format::number;

/// 一条绝对坐标的路径命令。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PathCommand {
    /// 从该点开始一条新子路径。
    MoveTo(Point),
    /// 画一条直线段到该点。
    LineTo(Point),
    /// 画一条带一个控制点的二次贝塞尔段。
    QuadraticTo {
        /// 控制点。
        control: Point,
        /// 终点。
        to: Point,
    },
    /// 画一条带两个控制点的三次贝塞尔段。
    CubicTo {
        /// 第一控制点。
        control1: Point,
        /// 第二控制点。
        control2: Point,
        /// 终点。
        to: Point,
    },
    /// 闭合当前子路径。
    Close,
}

/// 按绘制顺序排列的绝对路径命令序列。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PathData {
    /// 绘制顺序中的命令。
    pub commands: Vec<PathCommand>,
}

impl PathData {
    /// 创建空路径。
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加一个 move 命令。
    pub fn move_to(mut self, point: Point) -> Self {
        self.commands.push(PathCommand::MoveTo(point));
        self
    }

    /// 追加一个 line 命令。
    pub fn line_to(mut self, point: Point) -> Self {
        self.commands.push(PathCommand::LineTo(point));
        self
    }

    /// 追加一个二次曲线命令。
    pub fn quadratic_to(mut self, control: Point, to: Point) -> Self {
        self.commands.push(PathCommand::QuadraticTo { control, to });
        self
    }

    /// 追加一个三次曲线命令。
    pub fn cubic_to(mut self, control1: Point, control2: Point, to: Point) -> Self {
        self.commands.push(PathCommand::CubicTo { control1, control2, to });
        self
    }

    /// 闭合当前子路径。
    pub fn close(mut self) -> Self {
        self.commands.push(PathCommand::Close);
        self
    }

    /// 命令引用的全部点（含控制点）。
    ///
    /// 曲线边界基于这个保守凸包计算，不是精确的曲线极值。
    pub fn points(&self) -> Vec<Point> {
        let mut points = Vec::new();
        for command in &self.commands {
            match *command {
                PathCommand::MoveTo(point) | PathCommand::LineTo(point) => points.push(point),
                PathCommand::QuadraticTo { control, to } => {
                    points.push(control);
                    points.push(to);
                }
                PathCommand::CubicTo { control1, control2, to } => {
                    points.push(control1);
                    points.push(control2);
                    points.push(to);
                }
                PathCommand::Close => {}
            }
        }
        points
    }

    /// 引用点的轴对齐边界。
    pub fn bounds(&self) -> Option<Bounds> {
        let points = self.points();
        let first = *points.first()?;
        Some(points.iter().skip(1).fold(Bounds::from_point(first), |bounds, point| bounds.union(Bounds::from_point(*point))))
    }

    /// 将命令序列化为 SVG path 的 `d` 属性值。
    pub fn to_svg(&self) -> String {
        let mut data = String::new();
        for (index, command) in self.commands.iter().enumerate() {
            if index > 0 {
                data.push(' ');
            }
            match *command {
                PathCommand::MoveTo(point) => {
                    data.push('M');
                    push_command_point(&mut data, point);
                }
                PathCommand::LineTo(point) => {
                    data.push('L');
                    push_command_point(&mut data, point);
                }
                PathCommand::QuadraticTo { control, to } => {
                    data.push('Q');
                    push_command_point(&mut data, control);
                    data.push(' ');
                    push_command_point(&mut data, to);
                }
                PathCommand::CubicTo { control1, control2, to } => {
                    data.push('C');
                    push_command_point(&mut data, control1);
                    data.push(' ');
                    push_command_point(&mut data, control2);
                    data.push(' ');
                    push_command_point(&mut data, to);
                }
                PathCommand::Close => data.push('Z'),
            }
        }
        data
    }
}

fn push_command_point(data: &mut String, point: Point) {
    data.push_str(&number(point.x));
    data.push(' ');
    data.push_str(&number(point.y));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn d_serializes_absolute_commands() {
        let path = PathData::new()
            .move_to(Point::new(0.0, 0.0))
            .line_to(Point::new(10.0, 2.5))
            .quadratic_to(Point::new(12.0, 3.0), Point::new(14.0, 0.0))
            .cubic_to(Point::new(1.5, 2.5), Point::new(3.5, 4.5), Point::new(5.0, 0.0))
            .close();
        assert_eq!(path.to_svg(), "M0 0 L10 2.5 Q12 3 14 0 C1.5 2.5 3.5 4.5 5 0 Z");
    }

    #[test]
    fn bounds_cover_control_points() {
        let path = PathData::new().move_to(Point::new(0.0, 0.0)).line_to(Point::new(10.0, 4.0));
        let bounds = path.bounds().expect("non-empty");
        assert_eq!((bounds.min.x, bounds.min.y, bounds.max.x, bounds.max.y), (0.0, 0.0, 10.0, 4.0));
    }
}
